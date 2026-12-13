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
    wait_until(cx, "the picked folder", |c| {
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
fn a_project_without_folders_opens_empty(cx: &mut TestAppContext) {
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
    // A project without folders opens on its empty tree (ADR 0035).
    rigel_model::project::create_project(t.path(), "Docs").unwrap();
    open(&view, cx, t.path());
    settled(&view, cx);
    view.read_with(cx, |v, _| {
        assert!(v.opening.is_none(), "no 'nothing here' card");
        assert!(v.ws_mode() && !v.has_folder());
    });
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
    coll(&t2.path().join("two"), "Two");
    view.update(cx, |v, _| v.opening = None);
    open(&view, cx, t2.path());
    settled(&view, cx);
    assert_eq!(chooser(&view, cx).map(|c| c.len()), Some(2));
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
    wait_until(cx, "the project", |c| {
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

/// A project root holding the given collections (none of them a project itself).
fn project_with(dir: &Path, name: &str, colls: &[&str]) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join(rigel_model::project::PROJECT_FILE),
        format!("name = \"{name}\"\n"),
    )
    .unwrap();
    for c in colls {
        let d = dir.join(c);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("rigel.toml"),
            format!("name = \"{c}\"\nformat = 1\n"),
        )
        .unwrap();
    }
}

/// Wait for the project view; returns its root and member names.
fn opened_project(view: &Entity<AppView>, cx: &mut VisualTestContext) -> (PathBuf, Vec<String>) {
    wait_until(cx, "the project view", |c| {
        view.read_with(c, |v, _| v.opening.is_none() && v.wsh.view.is_some())
    });
    view.read_with(cx, |v, _| {
        let w = v.wsh.view.as_ref().unwrap();
        let mut names: Vec<String> = w.members.iter().map(|m| m.name.clone()).collect();
        names.sort();
        (w.root.clone(), names)
    })
}

#[gpui::test]
fn a_project_root_opens_directly_with_all_collections(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("shop");
    project_with(&p, "Shop", &["api", "web"]);
    let (view, cx) = welcome(cx);
    open(&view, cx, &p);
    let (root, names) = opened_project(&view, cx);
    assert_eq!(root, rigel_model::portable::canonicalize(&p).unwrap());
    assert_eq!(names, ["api", "web"]);
}

#[gpui::test]
fn the_parent_of_a_project_opens_the_project(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("shop");
    project_with(&p, "Shop", &["api", "web"]);
    let (view, cx) = welcome(cx);
    open(&view, cx, t.path());
    let (root, names) = opened_project(&view, cx);
    assert_eq!(root, rigel_model::portable::canonicalize(&p).unwrap());
    assert_eq!(names, ["api", "web"]);
}

#[gpui::test]
fn a_folder_with_two_projects_shows_the_chooser(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    project_with(&t.path().join("shop"), "Shop", &["api"]);
    project_with(&t.path().join("blog"), "Blog", &["web"]);
    let (view, cx) = welcome(cx);
    open(&view, cx, t.path());
    settled(&view, cx);
    let names: Vec<String> = chooser(&view, cx)
        .expect("a chooser")
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(names, ["Blog", "Shop"]);
    assert!(ws_root(&view, cx).is_none());
}

/// BUG-007: the title bar has a Rigel settings gear that opens the settings, and the Rigel
/// menu has "Settings…" bound to the same action.
#[gpui::test]
fn the_title_bar_gear_and_the_menu_open_rigel_settings(cx: &mut TestAppContext) {
    use crate::panels::host::Tool;
    let t = tempfile::tempdir().unwrap();
    project_with(&t.path().join("shop"), "Shop", &["api"]);
    let (view, cx) = welcome(cx);
    open(&view, cx, &t.path().join("shop"));
    let _ = opened_project(&view, cx);

    // The menu: Rigel > Settings… dispatches OpenAppSettings.
    let menus = crate::menus();
    let rigel = menus
        .iter()
        .find(|m| m.name == "Rigel")
        .expect("Rigel menu");
    let item = rigel.items.iter().find_map(|i| match i {
        gpui::MenuItem::Action { name, action, .. } if name.as_ref() == "Settings…" => {
            Some(action)
        }
        _ => None,
    });
    let action = item.expect("a Settings… item in the Rigel menu");
    assert!(
        action
            .as_any()
            .downcast_ref::<crate::actions::OpenAppSettings>()
            .is_some()
    );

    // The gear is drawn and a click opens the settings tool.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let b = cx
        .debug_bounds("open-app-settings")
        .expect("the title-bar gear is drawn");
    assert!(view.read_with(cx, |v, _| v.tools.open != Some(Tool::AppSettings)));
    cx.simulate_click(b.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| v.tools.open),
        Some(Tool::AppSettings)
    );
}

/// BUG-008: when the focused element goes away, the next render gives focus back to the app
/// view (otherwise macOS greys out every menu item).
#[gpui::test]
fn focus_returns_to_the_app_when_the_focused_element_is_dropped(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    project_with(&t.path().join("shop"), "Shop", &["api"]);
    let (view, cx) = welcome(cx);
    open(&view, cx, &t.path().join("shop"));
    let _ = opened_project(&view, cx);
    // The restore only happens in the active window.
    cx.update(|window, _| window.activate_window());
    // Focus a handle, then drop it: nothing is focused any more.
    cx.update(|window, app| {
        let h = app.focus_handle();
        window.focus(&h);
    });
    cx.update(|window, app| {
        assert!(window.focused(app).is_none(), "the dropped handle is gone");
    });
    // A resize forces a full draw.
    cx.simulate_resize(gpui::size(gpui::px(1281.), gpui::px(800.)));
    cx.run_until_parked();
    cx.update(|window, app| {
        let focus = view.read(app).focus.clone();
        assert!(focus.is_focused(window), "the app view took focus back");
    });
}

#[gpui::test]
fn the_parent_of_a_single_collection_project_opens_it(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    project_with(&t.path().join("shop"), "Shop", &["api"]);
    let (view, cx) = welcome(cx);
    open(&view, cx, t.path());
    let (root, names) = opened_project(&view, cx);
    assert_eq!(
        root,
        rigel_model::portable::canonicalize(&t.path().join("shop")).unwrap()
    );
    assert_eq!(names, ["api"]);
}

/// The shape of `examples/cross-service-e2e/project`, in a temp folder: opening the
/// project, its parent, and a collection folder inside it all open the one project.
#[gpui::test]
fn a_cross_service_shaped_project_opens_from_every_level(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let outer = t.path().join("cross-service-e2e");
    let p = outer.join("project");
    project_with(
        &p,
        "Cross",
        &[
            "collections/e2e",
            "collections/fake-data",
            "collections/load",
        ],
    );
    std::fs::create_dir_all(p.join("connections/databases")).unwrap();
    std::fs::create_dir_all(p.join("environments")).unwrap();
    std::fs::write(p.join("environments/local.toml"), "name = \"local\"\n").unwrap();
    let want = rigel_model::portable::canonicalize(&p).unwrap();
    for dir in [p.clone(), outer, p.join("collections")] {
        let (view, cx) = welcome(cx);
        open(&view, cx, &dir);
        let (root, names) = opened_project(&view, cx);
        assert_eq!(root, want, "opened from {}", dir.display());
        assert_eq!(
            names,
            [
                "collections/e2e",
                "collections/fake-data",
                "collections/load"
            ]
        );
    }
}

/// A project nested in the open project does not become a broken member: the collections
/// inside it are listed like any other (the CLI and MCP list them too).
#[gpui::test]
fn a_nested_project_inside_an_open_project_lists_its_collections(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("shop");
    project_with(&p, "Shop", &["api"]);
    project_with(&p.join("legacy"), "Legacy", &["old"]);
    let (view, cx) = welcome(cx);
    open(&view, cx, &p);
    let (_, names) = opened_project(&view, cx);
    assert_eq!(names, ["api", "old"]);
}
