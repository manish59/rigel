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
    vcx.simulate_keystrokes("secondary-shift-i");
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
    wait_until(vcx, "the imported folder", |c| {
        view.read_with(c, |v, _| {
            v.tools.qa_import().is_none()
                && v.ws
                    .as_ref()
                    .is_some_and(|w| w.root.canonicalize().is_ok_and(|r| r.starts_with(&want)))
        })
    });
    vcx.simulate_keystrokes("secondary-shift-i");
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

const ENV: &str = r#"{"name":"QA staging","values":[
  {"key":"base_url","value":"http://127.0.0.1:9","type":"default","enabled":true},
  {"key":"token","value":"s3cret","type":"secret","enabled":true}],
  "_postman_variable_scope":"environment"}"#;

/// Import a Postman environment with a collection open (⇧⌘I, pick, click the button):
/// it joins the open collection's environments; a second import of the same name is
/// saved as `QA staging-2` and the toast says so; nothing is overwritten (QA M1.20).
#[gpui::test]
fn postman_environment_joins_the_open_collection(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    c.request("A", "GET", "/a", "", "");
    c.env("local", &[("base", "http://127.0.0.1:9")]);
    let file = c.file("in/qa.postman_environment.json", ENV);
    let (view, vcx) = open_app(cx, &c.dir);
    let root = view.read_with(vcx, |v, _| v.ws.as_ref().unwrap().root.clone());
    let mut first: Option<Vec<u8>> = None;
    for (round, want) in [(1, "QA staging"), (2, "QA staging-2")] {
        vcx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
        vcx.simulate_keystrokes("secondary-shift-i");
        wait_until(vcx, "the import dialog", |c| {
            view.read_with(c, |v, _| v.tools.qa_import().is_some())
        });
        let imp = view.read_with(vcx, |v, _| v.tools.qa_import().unwrap());
        let f = file.clone();
        imp.update(vcx, |i, cx| i.qa_pick(f, cx));
        wait_until(vcx, "the environment preview", |c| {
            imp.read_with(c, |i, _| i.qa_plan().is_some_and(|p| p.environments == 1))
        });
        assert!(
            imp.read_with(vcx, |i, _| i.qa_adds_to_open()),
            "an environment is added to the open project"
        );
        super::qa_ui::click(vcx, "imp-go");
        wait_until(vcx, "the environment to be added", |c| {
            view.read_with(c, |v, _| {
                v.tools.qa_import().is_none()
                    && v.ws
                        .as_ref()
                        .is_some_and(|w| w.envs.iter().any(|e| e.name == want))
            })
        });
        let (same_root, names, toast) = view.read_with(vcx, |v, _| {
            let w = v.ws.as_ref().unwrap();
            (
                w.root == root,
                w.envs.iter().map(|e| e.name.clone()).collect::<Vec<_>>(),
                v.toast.clone().unwrap_or_default(),
            )
        });
        assert!(same_root, "no new folder was made");
        assert!(names.contains(&"local".to_owned()), "{names:?}");
        if round == 1 {
            assert_eq!(toast, "Added environment “QA staging” to e2e");
            first = Some(std::fs::read(c.dir.join("environments/qa-staging.toml")).unwrap());
        } else {
            assert!(
                toast.contains("“QA staging” already exists, saved as “QA staging-2”"),
                "{toast}"
            );
            assert_eq!(
                std::fs::read(c.dir.join("environments/qa-staging.toml")).unwrap(),
                first.clone().unwrap(),
                "the first import is not overwritten"
            );
            let text =
                std::fs::read_to_string(c.dir.join("environments/qa-staging-2.toml")).unwrap();
            assert!(
                text.contains("QA staging-2") && !text.contains("s3cret"),
                "{text}"
            );
        }
    }
}

/// With no project open every import asks which project it goes into (ADR 0033): the
/// Import dialog says so (no "Change…"), cURL from the clipboard opens the question, and the
/// answer is a new project with the collection in its `collections/` folder. With that
/// project open, a dropped file goes straight into it.
#[gpui::test]
fn imports_with_no_project_ask_which_project(cx: &mut TestAppContext) {
    let base = crate::paths::collections_dir();
    assert_eq!(base, crate::new_collection::default_parent());
    let (view, vcx) = super::open_view(cx, |window, cx| {
        crate::app::AppView::new(window, cx, None, true)
    });
    // The welcome screen's Import… button.
    super::qa_ui::click(vcx, "w-import");
    wait_until(vcx, "the import dialog", |c| {
        view.read_with(c, |v, _| v.tools.qa_import().is_some())
    });
    assert!(
        vcx.debug_bounds("imp-target").is_none(),
        "no folder to change"
    );
    vcx.simulate_keystrokes("escape");
    wait_until(vcx, "the dialog to close", |c| {
        view.read_with(c, |v, _| v.tools.qa_import().is_none())
    });
    // cURL from the clipboard (the palette command): asked where it goes.
    vcx.write_to_clipboard(gpui::ClipboardItem::new_string(
        "curl https://x.test/from-clipboard".to_owned(),
    ));
    super::qa_ui::palette(&view, vcx, "Import cURL from clipboard");
    wait_until(vcx, "the project question", |c| {
        view.read_with(c, |v, _| {
            v.welcome
                .new_collection
                .as_ref()
                .is_some_and(|d| matches!(d.kind, crate::new_collection::Kind::Import(_)))
        })
    });
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().to_owned();
    vcx.update(|w, a| {
        view.update(a, |v, cx| {
            let d = v.welcome.new_collection.as_mut().unwrap();
            d.parent = parent;
            let name = d.name.clone();
            name.update(cx, |s, cx| s.set_value("Clip", w, cx));
            v.create_new_collection(w, cx);
        })
    });
    wait_until(vcx, "the cURL folder to open", |c| {
        view.read_with(c, |v, _| v.ws.is_some() && v.opening.is_none())
    });
    let project = rigel_model::portable::canonicalize(&dir.path().join("clip")).unwrap();
    let first = view.read_with(vcx, |v, _| v.ws.as_ref().unwrap().root.clone());
    assert!(
        first.starts_with(project.join("collections")),
        "{}",
        first.display()
    );
    assert!(project.join("rigel-project.toml").is_file());
    // A file dropped on the window: into the open project.
    let file = dir.path().join("round.postman_collection.json");
    std::fs::write(&file, POSTMAN).unwrap();
    vcx.update(|w, a| view.update(a, |v, cx| v.import_dropped(&[file], w, cx)));
    wait_until(vcx, "the dropped folder to open", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none()
                && v.ws
                    .as_ref()
                    .is_some_and(|w| w.index.collection_name == "Round")
        })
    });
    let second = view.read_with(vcx, |v, _| v.ws.as_ref().unwrap().root.clone());
    assert!(
        second.starts_with(project.join("collections")),
        "{}",
        second.display()
    );
    assert_ne!(first, second);
}

/// An empty name in the New project dialog says "project", not "folder" (QA A1.4); New
/// folder keeps "folder".
#[gpui::test]
fn an_empty_project_name_is_refused_in_project_words(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, vcx) = open_app(cx, &c.dir);
    for (project, want) in [
        (true, "Give the project a name."),
        (false, "Give the folder a name."),
    ] {
        vcx.update(|w, a| {
            view.update(a, |v, cx| {
                if project {
                    v.open_new_project(w, cx);
                } else {
                    v.open_new_collection(w, cx);
                }
                let name = v.welcome.new_collection.as_ref().unwrap().name.clone();
                name.update(cx, |s, cx| s.set_value("", w, cx));
            })
        });
        // The edit's Change event clears the error: let it run first.
        vcx.run_until_parked();
        vcx.update(|w, a| view.update(a, |v, cx| v.create_new_collection(w, cx)));
        let err = view.read_with(vcx, |v, _| {
            v.welcome
                .new_collection
                .as_ref()
                .and_then(|d| d.error.clone())
        });
        assert_eq!(err.as_deref(), Some(want));
        vcx.update(|_, a| view.update(a, |v, cx| v.close_new_collection(cx)));
    }
}
