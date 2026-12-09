//! Window-level tests of the Body panel: form-data parts, files, bulk edit,
//! binary and raw modes act on the shared draft.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;
use rigel_app_core::state::body::{BodyMode, RawLanguage};
use rigel_model::{Body, Request};

use super::BodyPanel;
use crate::model::Draft;

struct Fixture {
    panel: Entity<BodyPanel>,
    draft: Entity<Draft>,
    dir: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::actions::bind(cx);
        crate::widgets::editor::bind(cx);
        crate::theme::set_dark(cx, true);
    });
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.png"), vec![1u8; 2048]).unwrap();
    std::fs::write(dir.path().join("b.txt"), b"bee").unwrap();
    let root = dir.path().to_owned();
    let draft = cx.new(|_| Draft::new(Request::new("r", "POST", "http://x"), false));
    let slot: Rc<RefCell<Option<Entity<BodyPanel>>>> = Rc::default();
    let (s2, d2) = (slot.clone(), draft.clone());
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| BodyPanel::new(d2, Some(root), window, cx));
        *s2.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let panel = slot.borrow().clone().unwrap();
    let vcx = VisualTestContext::from_window(window.into(), cx).into_mut();
    vcx.run_until_parked();
    (Fixture { panel, draft, dir }, vcx)
}

fn body(f: &Fixture, cx: &mut VisualTestContext) -> Body {
    f.draft.read_with(cx, |d, _| d.request.body.clone())
}

#[gpui::test]
async fn form_data_parts_files_and_types(cx: &mut TestAppContext) {
    let (f, cx) = open(cx);
    f.panel.update_in(cx, |p, w, cx| {
        p.set_mode(BodyMode::Multipart, w, cx);
        p.add_row(w, cx);
        let k = p.rows[0].key.clone();
        k.update(cx, |s, cx| s.set_value("docs", w, cx));
    });
    cx.run_until_parked();
    let (a, b) = (f.dir.path().join("a.png"), f.dir.path().join("b.txt"));
    f.panel.update(cx, |p, cx| p.drop_on_row(0, vec![a, b], cx));
    f.panel.update_in(cx, |p, w, cx| {
        let ct = p.rows[0].ctype.clone();
        ct.update(cx, |s, cx| s.set_value("image/png", w, cx));
        let fname = p.rows[0].fname.clone();
        fname.update(cx, |s, cx| s.set_value("x.png", w, cx));
    });
    cx.run_until_parked();
    let Body::Multipart { parts } = body(&f, cx) else {
        panic!("not multipart")
    };
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].key, "docs");
    assert_eq!(parts[0].file.as_deref(), Some("a.png"));
    assert_eq!(parts[0].more_files, ["b.txt"]);
    assert_eq!(parts[0].content_type.as_deref(), Some("image/png"));
    assert_eq!(parts[0].file_name.as_deref(), Some("x.png"));

    // Removing a chip, then switching to text keeps the part but drops files.
    f.panel.update(cx, |p, cx| p.remove_file(0, 0, cx));
    let Body::Multipart { parts } = body(&f, cx) else {
        panic!()
    };
    assert_eq!(parts[0].file.as_deref(), Some("b.txt"));
    assert!(parts[0].more_files.is_empty());
    f.panel
        .update_in(cx, |p, w, cx| p.set_kind(0, false, w, cx));
    let Body::Multipart { parts } = body(&f, cx) else {
        panic!()
    };
    assert_eq!(parts[0].file, None);
    assert_eq!(parts[0].file_name, None);

    // Dropping on the table makes a new file part per drop.
    let a = f.dir.path().join("a.png");
    f.panel
        .update_in(cx, |p, w, cx| p.drop_on_table(vec![a], w, cx));
    let Body::Multipart { parts } = body(&f, cx) else {
        panic!()
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1].key, "file");
    assert_eq!(parts[1].file.as_deref(), Some("a.png"));
}

#[gpui::test]
async fn bulk_edit_round_trips_form_data(cx: &mut TestAppContext) {
    let (f, cx) = open(cx);
    f.panel.update_in(cx, |p, w, cx| {
        p.set_mode(BodyMode::Multipart, w, cx);
        p.toggle_bulk(w, cx);
        let bulk = p.bulk.clone().unwrap();
        bulk.update(cx, |s, cx| {
            s.set_value(
                "meta={\"a\":1};type=application/json\nup=@a.png,b.txt;filename=z.png\n// off=1",
                w,
                cx,
            )
        });
    });
    cx.run_until_parked();
    let Body::Multipart { parts } = body(&f, cx) else {
        panic!()
    };
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0].content_type.as_deref(), Some("application/json"));
    assert_eq!(parts[1].more_files, ["b.txt"]);
    assert_eq!(parts[1].file_name.as_deref(), Some("z.png"));
    assert!(!parts[2].enabled);
    // Leaving bulk mode rebuilds the table from the draft.
    f.panel.update_in(cx, |p, w, cx| p.toggle_bulk(w, cx));
    f.panel.read_with(cx, |p, _| {
        assert_eq!(p.rows.len(), 3);
        assert!(p.rows[1].is_file && p.rows[1].files.len() == 2);
    });
}

#[gpui::test]
async fn binary_and_raw_modes(cx: &mut TestAppContext) {
    let (f, cx) = open(cx);
    f.panel
        .update_in(cx, |p, w, cx| p.set_mode(BodyMode::Binary, w, cx));
    let a = f.dir.path().join("a.png");
    f.panel.update(cx, |p, cx| p.drop_on_binary(vec![a], cx));
    f.panel
        .update_in(cx, |p, w, cx| p.set_binary_type("image/png", w, cx));
    cx.run_until_parked();
    assert_eq!(
        body(&f, cx),
        Body::Binary {
            path: "a.png".into(),
            content_type: Some("image/png".into()),
        }
    );

    f.panel.update_in(cx, |p, w, cx| {
        p.set_mode(BodyMode::Raw(RawLanguage::Yaml), w, cx);
    });
    let Body::Raw { content_type, .. } = body(&f, cx) else {
        panic!("not raw")
    };
    assert_eq!(content_type.as_deref(), Some("application/yaml"));

    f.panel.update_in(cx, |p, w, cx| {
        p.set_language(RawLanguage::Custom, w, cx);
        let ct = p.raw_ct.clone().unwrap();
        ct.update(cx, |s, cx| s.set_value("application/ld+json", w, cx));
    });
    cx.run_until_parked();
    let Body::Raw { content_type, .. } = body(&f, cx) else {
        panic!()
    };
    assert_eq!(content_type.as_deref(), Some("application/ld+json"));
    // JSON gets a validity line, YAML does not.
    f.panel
        .update_in(cx, |p, w, cx| p.set_language(RawLanguage::Json, w, cx));
    f.panel.read_with(cx, |p, _| {
        assert!(p.raw_status.is_none() || p.raw_status.as_ref().is_some_and(|s| !s.1.is_empty()))
    });
}

/// BUG-011: a file outside the collection is copied in or used in place (then allowed for
/// this collection only), "Remember my choice" sets the setting that skips the prompt,
/// and a path the user never picked stays blocked until "Allow this file".
#[gpui::test]
async fn outside_files_copy_use_in_place_remember_and_allow(cx: &mut TestAppContext) {
    use crate::model::{DraftEvent, OutsideFiles};
    use crate::outside_files::{OutsideFilesPref, allowed, is_allowed};
    use crate::widgets::file_pick::Placement;

    let (f, cx) = open(cx);
    let root = f.dir.path().to_owned();
    let other = tempfile::tempdir().unwrap();
    let file = |name: &str| {
        let p = other.path().join(name);
        std::fs::write(&p, name.as_bytes()).unwrap();
        p
    };
    let binary_path = |cx: &mut VisualTestContext| match body(&f, cx) {
        Body::Binary { path, .. } => path,
        b => panic!("not binary: {b:?}"),
    };
    f.panel
        .update_in(cx, |p, w, cx| p.set_mode(BodyMode::Binary, w, cx));

    // Ask (the default): the prompt waits; "Use from where it is" + "Remember my choice".
    let report = file("report.pdf");
    f.panel
        .update(cx, |p, cx| p.drop_on_binary(vec![report.clone()], cx));
    f.panel.read_with(cx, |p, _| assert!(p.ask.is_some()));
    f.panel.update(cx, |p, cx| {
        p.remember = true;
        p.choose_placement(Placement::AbsoluteReference, cx);
    });
    cx.run_until_parked();
    assert_eq!(binary_path(cx), report.to_string_lossy());
    assert!(is_allowed(&root, &report));
    // Sends pass exactly this file to the engine.
    let canon = std::fs::canonicalize(&report).unwrap();
    assert!(allowed(&root).contains(&canon));
    assert_eq!(
        cx.update(|_, cx| cx.global::<OutsideFilesPref>().0),
        OutsideFiles::InPlace
    );
    f.panel.read_with(cx, |p, _| assert!(p.blocked.is_none()));

    // The remembered setting skips the prompt.
    let second = file("second.bin");
    f.panel
        .update(cx, |p, cx| p.drop_on_binary(vec![second.clone()], cx));
    cx.run_until_parked();
    f.panel.read_with(cx, |p, _| assert!(p.ask.is_none()));
    assert_eq!(binary_path(cx), second.to_string_lossy());
    assert!(is_allowed(&root, &second));

    // Setting "Copy": copied into files/ (collision-safe), stored relative, no prompt.
    cx.update(|_, cx| cx.set_global(OutsideFilesPref(OutsideFiles::Copy)));
    for want in ["files/report.pdf", "files/report-2.pdf"] {
        f.panel
            .update(cx, |p, cx| p.drop_on_binary(vec![report.clone()], cx));
        cx.run_until_parked();
        f.panel.read_with(cx, |p, _| assert!(p.ask.is_none()));
        assert_eq!(binary_path(cx), want);
        assert!(root.join(want).is_file());
    }

    // A path the user never picked (a cloned collection): blocked until allowed.
    let cloned = file("id_rsa");
    f.draft.update(cx, |d, cx| {
        d.request.body = Body::Multipart {
            parts: vec![rigel_model::MultipartPart::file(
                "k",
                cloned.to_string_lossy(),
            )],
        };
        cx.emit(DraftEvent::Edited);
    });
    cx.run_until_parked();
    let canon = std::fs::canonicalize(&cloned).unwrap();
    f.panel
        .read_with(cx, |p, _| assert_eq!(p.blocked.as_ref(), Some(&canon)));
    assert!(!allowed(&root).contains(&canon));
    f.panel.update(cx, |p, cx| p.allow_blocked(cx));
    cx.run_until_parked();
    f.panel.read_with(cx, |p, _| assert!(p.blocked.is_none()));
    assert!(allowed(&root).contains(&canon));
}
