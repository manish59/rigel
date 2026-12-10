//! Sidebar and idle behaviour. The sidebar filter on a collection large
//! enough to filter off the UI thread: results arrive asynchronously, only the
//! newest query's result is shown, and growing a query narrows the previous
//! result correctly.

use gpui::TestAppContext;

use super::{Collection, open_app, wait_until};
use crate::app::RowKind;

/// 60 folders x 100 requests (more than the inline-filter limit).
fn big_collection() -> Collection {
    let c = Collection::new();
    for f in 0..60 {
        for r in 0..100 {
            let name = if f == 42 && r == 7 {
                "Refund unicorn".to_owned()
            } else {
                format!("List customer {f}-{r}")
            };
            c.file(
                &format!("team-{f:02}/r{r:03}.req.toml"),
                format!("name = \"{name}\"\nseq = {r}\nmethod = \"GET\"\nurl = \"{{{{base}}}}/c/{f}/{r}\"\n"),
            );
        }
    }
    c
}

fn shown(
    view: &gpui::Entity<crate::app::AppView>,
    cx: &mut gpui::VisualTestContext,
) -> Vec<String> {
    view.read_with(cx, |v, _| {
        v.rows
            .iter()
            .map(|r| match r.kind {
                RowKind::Folder { count, .. } => format!("{} ({count})", r.label),
                RowKind::Req { .. } => r.label.to_string(),
            })
            .collect()
    })
}

#[gpui::test]
fn large_sidebar_filter_shows_the_newest_query(cx: &mut TestAppContext) {
    let c = big_collection();
    let (view, cx) = open_app(cx, &c.dir);
    wait_until(cx, "the tree", |c| {
        view.read_with(c, |v, _| !v.rows.is_empty())
    });
    let top = shown(&view, cx);
    // Top-level folders open on load.
    assert_eq!(top.len(), 6060);
    assert_eq!(top[0], "team-00 (100)");

    // Type quickly: every keystroke starts a background filter; earlier
    // results must never replace a later one.
    for q in ["u", "un", "uni", "unic", "unicorn"] {
        view.update_in(cx, |v, window, cx| {
            v.filter.update(cx, |s, cx| s.set_value(q, window, cx));
        });
    }
    wait_until(cx, "the filter result", |c| {
        view.read_with(c, |v, _| !v.filter_pending())
    });
    assert_eq!(shown(&view, cx), ["team-42 (1)", "Refund unicorn"]);

    // Growing a query narrows the last result; the counts stay right.
    for q in ["customer 4", "customer 41-"] {
        view.update_in(cx, |v, window, cx| {
            v.filter.update(cx, |s, cx| s.set_value(q, window, cx));
        });
        wait_until(cx, "the filter result", |c| {
            view.read_with(c, |v, _| !v.filter_pending())
        });
    }
    let rows = shown(&view, cx);
    assert_eq!(rows.len(), 101, "{rows:?}");
    assert_eq!(rows[0], "team-41 (100)");

    // Clearing the filter brings the tree back at once.
    view.update_in(cx, |v, window, cx| {
        v.filter.update(cx, |s, cx| s.set_value("", window, cx));
    });
    assert_eq!(view.read_with(cx, |v, _| v.rows.len()), 6060);
}

/// A background window parks the text focus (no cursor blink, so no redraw
/// twice a second) and gets it back when it is active again.
#[gpui::test]
fn background_window_parks_the_text_focus(cx: &mut TestAppContext) {
    use gpui::Focusable as _;
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    let filter = view.read_with(cx, |v, _| v.filter.clone());
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let handle = cx.update(|window, cx| {
        let h = filter.read(cx).focus_handle(cx);
        window.focus(&h);
        h
    });
    cx.run_until_parked();
    assert!(cx.update(|window, _| handle.is_focused(window)));

    cx.deactivate_window();
    assert!(cx.update(|window, cx| window.focused(cx).is_none()));
    assert!(view.read_with(cx, |v, _| v.parked_focus.is_some()));

    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|window, _| handle.is_focused(window)));
    assert!(view.read_with(cx, |v, _| v.parked_focus.is_none()));
}

/// Esc in the inline rename field cancels it (the field passes Esc up as its
/// own action, which the app-wide Esc binding never saw).
#[gpui::test]
fn escape_cancels_an_inline_rename(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file(
        "a.req.toml",
        "name = \"A\"\nmethod = \"GET\"\nurl = \"http://h/\"\n",
    );
    let (view, cx) = open_app(cx, &c.dir);
    wait_until(cx, "the tree", |c| {
        view.read_with(c, |v, _| !v.rows.is_empty())
    });
    cx.update(|window, app| view.update(app, |v, cx| v.start_rename("a.req.toml", window, cx)));
    cx.run_until_parked();
    assert!(view.read_with(cx, |v, _| v.rename.is_some()));
    cx.simulate_keystrokes("x escape");
    cx.run_until_parked();
    assert!(view.read_with(cx, |v, _| v.rename.is_none()));
    // Nothing was renamed.
    assert!(c.dir.join("a.req.toml").exists());
    assert!(view.read_with(cx, |v, _| v.rows.iter().any(|r| r.label.as_ref() == "A")));
}

/// "New folder" in a long collection: the new folder's name field is scrolled into view
/// (QA B1.2 found it drawn below the fold, so typing went to an unseen field).
#[gpui::test]
fn new_folder_scrolls_its_name_field_into_view(cx: &mut TestAppContext) {
    let c = Collection::new();
    for r in 0..80 {
        c.file(
            &format!("r{r:03}.req.toml"),
            format!(
                "name = \"Request {r}\"\nseq = {r}\nmethod = \"GET\"\nurl = \"http://x/{r}\"\n"
            ),
        );
    }
    let (view, cx) = open_app(cx, &c.dir);
    wait_until(cx, "the tree", |c| {
        view.read_with(c, |v, _| v.rows.len() == 80)
    });
    let offset = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |v, _| {
            v.sidebar_scroll.0.borrow().base_handle.offset().y
        })
    };
    assert_eq!(offset(cx), gpui::px(0.));
    view.update(cx, |v, cx| v.new_folder_in("", cx));
    wait_until(cx, "the rename field", |c| {
        view.read_with(c, |v, _| v.rename.is_some())
    });
    wait_until(cx, "the list to scroll", |c| offset(c) < gpui::px(0.));
}

/// A context menu opened near the bottom of the window stays inside it (QA B1.4 found its
/// last items, Delete among them, below the window edge).
#[gpui::test]
fn context_menu_near_the_bottom_stays_in_the_window(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file(
        "a.req.toml",
        "name = \"A\"\nmethod = \"GET\"\nurl = \"http://x/\"\n",
    );
    let (view, cx) = open_app(cx, &c.dir);
    wait_until(cx, "the tree", |c| {
        view.read_with(c, |v, _| !v.rows.is_empty())
    });
    cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(600.)));
    cx.run_until_parked();
    let body = cx.debug_bounds("sidebar-body").expect("sidebar drawn");
    let at = gpui::point(body.center().x, body.bottom() - gpui::px(10.));
    cx.simulate_event(gpui::MouseDownEvent {
        button: gpui::MouseButton::Right,
        position: at,
        modifiers: gpui::Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    wait_until(cx, "the menu", |c| {
        view.read_with(c, |v, _| v.menu.is_some())
    });
    let menu = cx.debug_bounds("ctx-menu").expect("menu drawn");
    assert!(menu.bottom() <= gpui::px(600.), "menu at {menu:?}");
    assert!(menu.top() < at.y, "the menu moved up");
}

/// The welcome screen scrolls when its content is taller than the window, so the Recent
/// projects list is reachable at 1280x800 (QA A1.6).
#[gpui::test]
fn welcome_scrolls_to_the_recent_list(cx: &mut TestAppContext) {
    let (view, cx) = super::open_view(cx, |window, cx| {
        crate::app::AppView::new(window, cx, None, true)
    });
    view.update(cx, |v, cx| {
        v.settings.recent_projects = (0..12)
            .map(|i| std::path::PathBuf::from(format!("/tmp/recent-{i}")))
            .collect();
        cx.notify();
    });
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    cx.run_until_parked();
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    let page = cx.debug_bounds("welcome-scroll").expect("welcome drawn");
    let last = view.read_with(cx, |v, _| v.settings.recent_projects.len() - 1);
    let key: &'static str = format!("recent-{last}").leak();
    let before = cx.debug_bounds(key).expect("recent row drawn");
    assert!(
        before.bottom() > page.bottom(),
        "the list ends below the fold: {before:?} {page:?}"
    );
    cx.simulate_event(gpui::MouseMoveEvent {
        position: page.center(),
        pressed_button: None,
        modifiers: gpui::Modifiers::none(),
    });
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: page.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-2000.))),
        modifiers: gpui::Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    cx.run_until_parked();
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    let after = cx.debug_bounds(key).expect("recent row drawn");
    assert!(
        after.top() < before.top(),
        "the page scrolled: {before:?} -> {after:?}"
    );
    assert!(
        after.bottom() <= page.bottom(),
        "the row is in view: {before:?} -> {after:?} {page:?}"
    );
}

/// Typing `oauth` into the filter (⇧⌘F, then keys) lists the requests that contain it
/// before those that only match letter by letter (QA B1.6).
#[gpui::test]
fn filter_lists_substring_matches_first(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    c.request("Digest (MD5, qop=auth)", "GET", "/digest", "", "");
    c.request("Basic", "GET", "/basic", "", "");
    c.request("OAuth2 client credentials", "POST", "/token", "", "");
    c.request("OAuth2 password", "POST", "/token", "", "");
    let (view, cx) = open_app(cx, &c.dir);
    wait_until(cx, "the tree", |c| {
        view.read_with(c, |v, _| v.rows.len() == 4)
    });
    cx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-shift-f"
    } else {
        "ctrl-shift-f"
    });
    cx.simulate_input("OAuth");
    cx.run_until_parked();
    wait_until(cx, "the filter result", |c| {
        view.read_with(c, |v, _| !v.filter_pending() && v.rows.len() == 3)
    });
    assert_eq!(
        shown(&view, cx),
        [
            "OAuth2 client credentials",
            "OAuth2 password",
            "Digest (MD5, qop=auth)"
        ]
    );
}

/// The mouse wheel scrolls a long sidebar (QA: rows below the fold are reached by scrolling).
#[gpui::test]
fn wheel_scrolls_the_sidebar(cx: &mut TestAppContext) {
    let c = Collection::new();
    for r in 0..80 {
        c.file(
            &format!("r{r:03}.req.toml"),
            format!(
                "name = \"Request {r}\"\nseq = {r}\nmethod = \"GET\"\nurl = \"http://x/{r}\"\n"
            ),
        );
    }
    let (view, cx) = open_app(cx, &c.dir);
    wait_until(cx, "the tree", |c| {
        view.read_with(c, |v, _| v.rows.len() == 80)
    });
    let body = cx.debug_bounds("sidebar-body").expect("sidebar drawn");
    cx.simulate_event(gpui::MouseMoveEvent {
        position: body.center(),
        pressed_button: None,
        modifiers: gpui::Modifiers::none(),
    });
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: body.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-300.))),
        modifiers: gpui::Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    cx.run_until_parked();
    let y = view.read_with(cx, |v, _| {
        v.sidebar_scroll.0.borrow().base_handle.offset().y
    });
    assert!(y < gpui::px(0.), "the list scrolled ({y:?})");
}

/// Rename the sidebar row at `path` to `name` through the inline field.
fn rename_row(
    view: &gpui::Entity<crate::app::AppView>,
    cx: &mut gpui::VisualTestContext,
    path: &str,
    name: &str,
) {
    let p = path.to_owned();
    cx.update(|window, app| view.update(app, |v, cx| v.start_rename(&p, window, cx)));
    cx.run_until_parked();
    let input = view
        .read_with(cx, |v, _| v.rename.as_ref().map(|r| r.input.clone()))
        .expect("the rename field");
    let n = name.to_owned();
    cx.update(|window, app| input.update(app, |s, cx| s.set_value(n, window, cx)));
    view.update(cx, |v, cx| v.commit_rename(cx));
    cx.run_until_parked();
}

/// BUG-010: renaming a request and its folder renames the file and the directory; the
/// open tab (with unsaved edits) follows, saves to the new file, and a load profile and
/// a run configuration that pointed at them are rewritten.
#[gpui::test]
fn rename_moves_files_and_the_open_tab_follows(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file("users/folder.toml", "name = \"Users\"\nseq = 1\n");
    c.file(
        "users/get.req.toml",
        "name = \"Get\"\nseq = 1\nmethod = \"GET\"\nurl = \"http://h/\"\n",
    );
    c.file(
        "load/soak.load.toml",
        "name = \"Soak\"\nsetup = \"users/get.req.toml\"\n\n[target]\npath = \"users\"\n",
    );
    c.file(
        "runs/smoke.run.toml",
        "name = \"Smoke\"\nselection = [\"users/get.req.toml\"]\n",
    );
    let (view, cx) = open_app(cx, &c.dir);
    wait_until(cx, "the tree", |c| {
        view.read_with(c, |v, _| {
            v.rows
                .iter()
                .any(|r| r.path.as_ref() == "users/get.req.toml")
        })
    });
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.open_request("users/get.req.toml", window, cx)
        })
    });
    wait_until(cx, "the request tab", |c| {
        view.read_with(c, |v, _| v.active_live().is_some())
    });
    // An unsaved edit in the open tab.
    view.update(cx, |v, cx| {
        let draft = v.active_live().map(|l| l.draft.clone()).unwrap();
        draft.update(cx, |d, _| {
            d.request.url = "http://h/edited".into();
            d.dirty = true;
        });
        let ix = v.active;
        v.tabs[ix].dirty = true;
    });

    rename_row(&view, cx, "users/get.req.toml", "Fetch user");
    assert!(c.dir.join("users/fetch-user.req.toml").exists());
    assert!(!c.dir.join("users/get.req.toml").exists());
    let src =
        |cx: &mut gpui::VisualTestContext| view.read_with(cx, |v, _| v.tabs[v.active].src.clone());
    assert_eq!(src(cx).as_deref(), Some("users/fetch-user.req.toml"));
    wait_until(cx, "the renamed row", |c| {
        view.read_with(c, |v, _| {
            v.rows
                .iter()
                .any(|r| r.path.as_ref() == "users/fetch-user.req.toml")
        })
    });

    rename_row(&view, cx, "users", "People");
    assert!(c.dir.join("people/fetch-user.req.toml").exists());
    assert!(!c.dir.join("users").exists());
    assert_eq!(src(cx).as_deref(), Some("people/fetch-user.req.toml"));
    assert!(view.read_with(cx, |v, _| v.expanded.contains("people")));
    wait_until(cx, "the renamed folder", |c| {
        view.read_with(c, |v, _| {
            v.rows
                .iter()
                .any(|r| r.path.as_ref() == "people/fetch-user.req.toml")
                && v.rows.iter().any(|r| r.label.as_ref() == "People")
        })
    });
    // The tab kept its edit and its title, and saves to the new file.
    assert!(view.read_with(cx, |v, _| v.tabs[v.active].dirty));
    assert_eq!(
        view.read_with(cx, |v, _| v.tabs[v.active].title.clone()),
        "Fetch user"
    );
    cx.update(|window, app| view.update(app, |v, cx| v.save(window, cx)));
    cx.run_until_parked();
    let saved = rigel_workspace::load_request(&c.dir.join("people/fetch-user.req.toml")).unwrap();
    assert_eq!(saved.name, "Fetch user");
    assert_eq!(saved.url, "http://h/edited");
    assert!(!c.dir.join("users").exists());

    // Saved references point at the new paths.
    let lp = rigel_model::load::load_profile(&c.dir.join("load/soak.load.toml")).unwrap();
    assert_eq!(lp.target.path, "people");
    assert_eq!(lp.setup, "people/fetch-user.req.toml");
    let rc = rigel_model::run_config::load_run_config(&c.dir.join("runs/smoke.run.toml")).unwrap();
    assert_eq!(rc.selection, ["people/fetch-user.req.toml"]);
}

/// The "No requests yet" hint is laid over the list: it shows for an empty collection only,
/// never over empty folders (it covered their rows).
#[gpui::test]
fn the_empty_hint_never_covers_empty_folders(cx: &mut TestAppContext) {
    let empty = Collection::new();
    let (_view, cx1) = open_app(cx, &empty.dir);
    wait_until(cx1, "the empty hint", |c| {
        c.debug_bounds("ws-empty").is_some()
    });
    // Below the folder's row and inside the sidebar: never over the footer.
    let hint = cx1.debug_bounds("ws-empty").unwrap();
    let body = cx1.debug_bounds("sidebar-body").unwrap();
    assert!(
        hint.top() >= body.top() + gpui::px(crate::theme::row_h() * 0.9),
        "the hint sits under the folder's row: {hint:?} in {body:?}"
    );
    assert!(
        hint.bottom() <= body.bottom(),
        "the hint stays inside the sidebar: {hint:?} in {body:?}"
    );

    let folders = Collection::new();
    folders.file("a/folder.toml", "name = \"A\"\n");
    folders.file("b/folder.toml", "name = \"B\"\n");
    let (view, cx2) = open_app(cx, &folders.dir);
    wait_until(cx2, "the folders", |c| {
        view.read_with(c, |v, _| {
            v.rows
                .iter()
                .filter(|r| matches!(r.kind, RowKind::Folder { .. }))
                .count()
                == 2
        })
    });
    assert!(
        cx2.debug_bounds("ws-empty").is_none(),
        "no hint over folders"
    );
}
