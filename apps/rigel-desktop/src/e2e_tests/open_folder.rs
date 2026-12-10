//! Opening a folder: a collection opens; a folder holding collections shows a
//! chooser; a folder with none says so; a bad path shows an error in place;
//! Cancel keeps the current collection. Never a walk of the whole tree.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::{Collection, open_app, open_view, wait_until};
use crate::app::AppView;
use crate::open_ui::OpenState;

/// A collection that is its own project (so it opens), in a folder that is not one.
fn coll(dir: &Path, name: &str) {
    crate::test_project::make_bare(dir);
    std::fs::write(
        dir.join("rigel.toml"),
        format!("name = \"{name}\"\nformat = 1\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("ping.req.toml"),
        "name = \"Ping\"\nmethod = \"GET\"\nurl = \"http://127.0.0.1:9/\"\n",
    )
    .unwrap();
}

fn welcome(cx: &mut TestAppContext) -> (Entity<AppView>, &mut VisualTestContext) {
    open_view(cx, |window, cx| AppView::new(window, cx, None, true))
}

fn open(view: &Entity<AppView>, cx: &mut VisualTestContext, dir: &Path) {
    let d = dir.to_path_buf();
    cx.update(|window, app| view.update(app, |v, cx| v.open_workspace(d, window, cx)));
}

/// Wait until the open flow settled (not loading any more).
fn settled(view: &Entity<AppView>, cx: &mut VisualTestContext) {
    wait_until(cx, "the open to finish", |c| {
        view.read_with(c, |v, _| {
            !matches!(v.opening, Some(OpenState::Loading { .. }))
        })
    });
}

fn chooser(view: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<Vec<(String, String)>> {
    view.read_with(cx, |v, _| match &v.opening {
        Some(OpenState::Choose { found, .. }) => Some(
            found
                .iter()
                .map(|f| (f.name.clone(), f.rel.clone()))
                .collect(),
        ),
        _ => None,
    })
}

fn ws_root(view: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<PathBuf> {
    view.read_with(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
}

#[gpui::test]
fn folder_of_collections_shows_a_chooser_and_opens_the_pick(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    coll(&t.path().join("orders"), "Orders");
    coll(&t.path().join("signup"), "Signup");
    coll(&t.path().join("services/billing"), "Billing");
    let (view, cx) = welcome(cx);
    open(&view, cx, t.path());
    settled(&view, cx);
    assert_eq!(
        chooser(&view, cx).expect("a chooser"),
        [
            ("Orders".to_owned(), "orders".to_owned()),
            ("Billing".to_owned(), "services/billing".to_owned()),
            ("Signup".to_owned(), "signup".to_owned()),
        ]
    );
    assert!(ws_root(&view, cx).is_none(), "nothing opened yet");

    // Pick one: it opens, the chooser goes away.
    let pick = view.read_with(cx, |v, _| match &v.opening {
        Some(OpenState::Choose { found, .. }) => found[0].root.clone(),
        _ => unreachable!(),
    });
    view.update(cx, |v, _| v.opening = None);
    open(&view, cx, &pick);
    wait_until(cx, "the picked collection", |c| {
        view.read_with(c, |v, _| v.ws.is_some())
    });
    assert!(view.read_with(cx, |v, _| v.opening.is_none()));
    assert_eq!(
        view.read_with(cx, |v, _| v
            .ws
            .as_ref()
            .unwrap()
            .index
            .collection_name
            .clone()),
        "Orders"
    );
}

#[gpui::test]
fn folder_without_a_collection_says_so(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("docs/notes")).unwrap();
    let (view, cx) = welcome(cx);
    open(&view, cx, t.path());
    settled(&view, cx);
    // Not a project: asked first (ADR 0033); refusing opens nothing.
    assert!(view.read_with(cx, |v, _| matches!(
        v.opening,
        Some(OpenState::NoProject {
            collection: false,
            ..
        })
    )));
    cx.update(|window, app| view.update(app, |v, cx| assert!(v.dismiss_opening(window, cx))));
    assert!(ws_root(&view, cx).is_none());
    assert!(!t.path().join(rigel_model::project::PROJECT_FILE).exists());
    // A project without collections says so.
    rigel_model::project::create_project(t.path(), "Docs").unwrap();
    open(&view, cx, t.path());
    settled(&view, cx);
    assert!(view.read_with(cx, |v, _| matches!(
        v.opening,
        Some(OpenState::NoCollection {
            truncated: false,
            ..
        })
    )));
    // Escape closes it.
    cx.update(|window, app| view.update(app, |v, cx| assert!(v.dismiss_opening(window, cx))));
    assert!(view.read_with(cx, |v, _| v.opening.is_none()));
}

#[gpui::test]
fn huge_dependency_tree_is_not_walked(cx: &mut TestAppContext) {
    // ~6k files under node_modules and deep source trees, one collection.
    let t = tempfile::tempdir().unwrap();
    for i in 0..30 {
        for j in 0..10 {
            let d = t
                .path()
                .join(format!("node_modules/p{i}/node_modules/d{j}/lib"));
            std::fs::create_dir_all(&d).unwrap();
            for k in 0..20 {
                std::fs::write(d.join(format!("f{k}.js")), "x").unwrap();
            }
        }
    }
    coll(&t.path().join("node_modules/p1/rigel-coll"), "Hidden dep");
    coll(&t.path().join("src/api-tests"), "Api tests");
    coll(&t.path().join("a/b/c/d/e/too-deep"), "Too deep");
    let (view, cx) = welcome(cx);
    let t0 = Instant::now();
    open(&view, cx, t.path());
    settled(&view, cx);
    let ms = t0.elapsed().as_millis();
    assert_eq!(
        chooser(&view, cx).expect("a chooser"),
        [("Api tests".to_owned(), "src/api-tests".to_owned())]
    );
    assert!(view.read_with(cx, |v, _| matches!(
        v.opening,
        Some(OpenState::Choose {
            truncated: true,
            ..
        })
    )));
    assert!(ms < 5_000, "open took {ms} ms");
}

#[gpui::test]
fn missing_folder_shows_an_error_and_keeps_the_open_collection(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    let before = ws_root(&view, cx);
    let t = tempfile::tempdir().unwrap();
    open(&view, cx, &t.path().join("gone"));
    settled(&view, cx);
    let msg = view.read_with(cx, |v, _| match &v.opening {
        Some(OpenState::Failed { message, .. }) => message.clone(),
        _ => String::new(),
    });
    assert!(msg.contains("does not exist"), "{msg}");
    assert_eq!(ws_root(&view, cx), before);

    // A folder of collections over an open one: chooser, current one stays.
    let t2 = tempfile::tempdir().unwrap();
    coll(&t2.path().join("one"), "One");
    view.update(cx, |v, _| v.opening = None);
    open(&view, cx, t2.path());
    settled(&view, cx);
    assert_eq!(chooser(&view, cx).map(|c| c.len()), Some(1));
    assert_eq!(ws_root(&view, cx), before);
}

#[gpui::test]
fn cancel_keeps_the_current_collection(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    let before = ws_root(&view, cx);
    let t = tempfile::tempdir().unwrap();
    coll(t.path(), "Other");
    // Start opening and cancel before the result can arrive.
    let d = t.path().to_path_buf();
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.open_workspace(d, window, cx);
            assert!(matches!(v.opening, Some(OpenState::Loading { .. })));
            assert!(v.dismiss_opening(window, cx));
        })
    });
    // Let the background job finish: its result is dropped.
    for _ in 0..10 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    cx.run_until_parked();
    assert!(view.read_with(cx, |v, _| v.opening.is_none()));
    assert_eq!(ws_root(&view, cx), before);
}

#[gpui::test]
fn loading_card_waits_before_showing(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    coll(t.path(), "Quick");
    let (view, cx) = welcome(cx);
    open(&view, cx, t.path());
    // Immediately after the call: loading, but the card is not shown yet.
    assert!(view.read_with(cx, |v, _| matches!(
        v.opening,
        Some(OpenState::Loading { shown: false, .. })
    )));
    wait_until(cx, "the collection", |c| {
        view.read_with(c, |v, _| v.ws.is_some())
    });
    assert!(view.read_with(cx, |v, _| v.opening.is_none()));
    // "Refreshing" is gone once the re-scan ended, also when its show-delay
    // fires after that (it used to stick).
    for _ in 0..6 {
        std::thread::sleep(crate::open_ui::REVAL_SHOW_AFTER / 3);
        cx.run_until_parked();
    }
    wait_until(cx, "the re-scan", |c| {
        view.read_with(c, |v, _| !v.reval_shown)
    });
}
