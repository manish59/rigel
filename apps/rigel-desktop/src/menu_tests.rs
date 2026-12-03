//! Window-level tests: right-click opens context menus and items run.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext, point, px,
};
use gpui_component::Root;

use crate::app::{AppView, MenuTarget};

fn open_app(cx: &mut TestAppContext) -> (Entity<AppView>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::actions::bind(cx);
        crate::theme::set_dark(cx, true);
    });
    let dir = tempfile::tempdir().unwrap().keep();
    rigel_model::fs::save_collection(&dir, &crate::demo::collection(1)).unwrap();
    let slot: Rc<RefCell<Option<Entity<AppView>>>> = Rc::default();
    let s2 = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx, Some(dir.clone()), true));
        *s2.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = slot.borrow().clone().unwrap();
    let vcx = VisualTestContext::from_window(window.into(), cx).into_mut();
    // The collection opens on the shared tokio runtime: give it real time.
    vcx.executor().allow_parking();
    for _ in 0..200 {
        vcx.run_until_parked();
        if view.read_with(vcx, |v, _| v.ws.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    vcx.run_until_parked();
    (view, vcx)
}

fn right_click(cx: &mut VisualTestContext, x: f32, y: f32) {
    let position = point(px(x), px(y));
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Right,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
    });
    cx.run_until_parked();
}

fn menu_target(view: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<MenuTarget> {
    view.read_with(cx, |v, _| v.menu.as_ref().map(|m| m.target.clone()))
}

#[gpui::test]
async fn right_click_on_a_sidebar_row_opens_the_menu(cx: &mut TestAppContext) {
    let (view, cx) = open_app(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    // Scan the sidebar column for the first folder row.
    let mut hit = None;
    for y in (60..500).step_by(6) {
        right_click(cx, 120.0, y as f32);
        if let Some(MenuTarget::Row { path, is_folder }) = menu_target(&view, cx) {
            hit = Some((y, path, is_folder));
            break;
        }
    }
    let (_, path, _) = hit.expect("right-click on a sidebar row must open its context menu");
    assert!(!path.is_empty());
}

/// Click the menu item `ix` of the open menu (28px rows, 4px padding).
fn click_menu_item(view: &Entity<AppView>, ix: usize, cx: &mut VisualTestContext) {
    let pos = view
        .read_with(cx, |v, _| v.menu.as_ref().map(|m| m.pos))
        .unwrap();
    let position = point(pos.x + px(30.), pos.y + px(4. + 28. * ix as f32 + 14.));
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
    });
    cx.run_until_parked();
}

fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    mut ok: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..200 {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        if ok(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

#[gpui::test]
async fn menu_items_run_and_rename_opens_the_field(cx: &mut TestAppContext) {
    let (view, cx) = open_app(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    for y in (60..500).step_by(6) {
        right_click(cx, 120.0, y as f32);
        if matches!(menu_target(&view, cx), Some(MenuTarget::Row { .. })) {
            break;
        }
    }
    assert!(menu_target(&view, cx).is_some(), "the menu must open");
    // "Rename" is the third item of both the folder and the request menu.
    click_menu_item(&view, 2, cx);
    assert!(
        menu_target(&view, cx).is_none(),
        "clicking an item closes the menu"
    );
    wait_until(cx, "the inline rename field", |cx| {
        view.read_with(cx, |v, _| v.rename.is_some())
    });
}

#[gpui::test]
async fn new_folder_is_named_by_typing_and_requests_nest_one_deeper(cx: &mut TestAppContext) {
    let (view, cx) = open_app(cx);
    view.update(cx, |v, cx| v.new_folder_in("", cx));
    wait_until(cx, "the rename field for the new folder", |cx| {
        view.read_with(cx, |v, _| v.rename.is_some())
    });
    // Typing replaces the selected default name instead of extending it.
    cx.simulate_input("Billing");
    view.update(cx, |v, cx| v.commit_rename(cx));
    let (folder, depth) = {
        let mut found = None;
        wait_until(cx, "the renamed folder row", |cx| {
            found = view.read_with(cx, |v, _| {
                v.rows
                    .iter()
                    .find(|r| r.label == "Billing")
                    .map(|r| (r.path.clone(), r.depth))
            });
            found.is_some()
        });
        found.unwrap()
    };
    assert!(
        !view.read_with(cx, |v, _| v
            .rows
            .iter()
            .any(|r| r.label.contains("New folder"))),
        "the default name must be replaced, not extended"
    );
    cx.update(|window, cx| view.update(cx, |v, cx| v.new_request_in(&folder, window, cx)));
    wait_until(cx, "the request row inside the folder", |cx| {
        view.read_with(cx, |v, _| {
            v.rows
                .iter()
                .any(|r| r.path.starts_with(&format!("{folder}/")))
        })
    });
    let child_depth = view.read_with(cx, |v, _| {
        v.rows
            .iter()
            .find(|r| r.path.starts_with(&format!("{folder}/")))
            .map(|r| r.depth)
    });
    assert_eq!(child_depth, Some(depth + 1));
}

#[gpui::test]
async fn a_tab_renames_its_request_on_disk(cx: &mut TestAppContext) {
    let (view, cx) = open_app(cx);
    let path = view.read_with(cx, |v, _| {
        v.rows
            .iter()
            .find(|r| matches!(r.kind, crate::app::RowKind::Req { .. }))
            .map(|r| r.path.clone())
            .unwrap()
    });
    cx.update(|window, app| view.update(app, |v, cx| v.open_request(&path, window, cx)));
    wait_until(cx, "the request tab", |cx| {
        view.read_with(cx, |v, _| {
            v.tabs.iter().any(|t| t.src.as_deref() == Some(&path))
        })
    });
    let id = view.read_with(cx, |v, _| {
        v.tabs
            .iter()
            .find(|t| t.src.as_deref() == Some(&path))
            .unwrap()
            .id
    });
    cx.update(|window, app| view.update(app, |v, cx| v.start_tab_rename(id, window, cx)));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| v.rename.as_ref().and_then(|r| r.tab)),
        Some(id),
        "the field opens in the tab, not the sidebar"
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    // The app selects the name on the next display frame, which the test platform
    // does not drive; select it the way the user could.
    cx.dispatch_action(gpui_component::input::SelectAll);
    cx.simulate_input("Renamed from tab");
    view.update(cx, |v, cx| v.commit_rename(cx));
    wait_until(cx, "the renamed sidebar row and tab", |cx| {
        view.read_with(cx, |v, _| {
            v.rows.iter().any(|r| r.label == "Renamed from tab")
                && v.tabs
                    .iter()
                    .any(|t| t.id == id && t.title == "Renamed from tab")
        })
    });
}

#[gpui::test]
async fn a_scratch_tab_can_be_renamed(cx: &mut TestAppContext) {
    let (view, cx) = open_app(cx);
    cx.update(|window, app| view.update(app, |v, cx| v.new_scratch(window, cx)));
    cx.run_until_parked();
    let id = view.read_with(cx, |v, _| v.tabs.last().unwrap().id);
    cx.update(|window, app| view.update(app, |v, cx| v.start_tab_rename(id, window, cx)));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.dispatch_action(gpui_component::input::SelectAll);
    cx.simulate_input("Scratch probe");
    view.update(cx, |v, cx| v.commit_rename(cx));
    cx.run_until_parked();
    assert!(view.read_with(cx, |v, _| {
        v.tabs
            .iter()
            .any(|t| t.id == id && t.title == "Scratch probe")
    }));
}

#[gpui::test]
async fn many_tabs_overflow_into_a_list_that_can_activate_any_tab(cx: &mut TestAppContext) {
    let (view, cx) = open_app(cx);
    for _ in 0..30 {
        cx.update(|window, app| {
            view.update(app, |v, cx| v.new_scratch(window, cx));
        });
    }
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.tabs.len()), 30);
    // Open the overflow list and render with it open.
    view.update(cx, |v, cx| {
        v.tab_menu_open = true;
        cx.notify();
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    view.update_in(cx, |v, window, cx| v.activate(3, window, cx));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.active), 3);
}

#[test]
fn tab_width_is_content_sized_and_bounded() {
    use crate::tabbar::tab_width;
    assert_eq!(tab_width("x", false), 112.0);
    assert_eq!(tab_width(&"long title ".repeat(20), false), 220.0);
    assert!(tab_width("List users", false) > 112.0);
    assert_eq!(tab_width("anything", true), 112.0);
}
