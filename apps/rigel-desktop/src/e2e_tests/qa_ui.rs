//! Drive a window the way a user does: find a control by its debug selector (the element
//! id, see `crate::ui::id_div`), check it is drawn, inside the window and not zero-sized,
//! then click it or type into it. A missing, hidden or clipped control fails the test.
//!
//! Live-service helpers: `live()` fails without `RIGEL_TEST_SERVICES=1` (the opt-in
//! suites of `scripts/test-services.sh`); `svc` reads a `RIGEL_TEST_*` address with the
//! testenv default.

use gpui::{Bounds, Modifiers, Pixels, VisualTestContext};

/// Draw a fresh frame so the selector map is current.
pub fn frame(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Bounds of `sel` in the last frame, if drawn.
pub fn bounds(cx: &mut VisualTestContext, sel: &str) -> Option<Bounds<Pixels>> {
    frame(cx);
    // `debug_bounds` wants a `'static` key; test-only, a few bytes per lookup.
    let key: &'static str = Box::leak(sel.to_owned().into_boxed_str());
    cx.debug_bounds(key)
}

/// `sel` is drawn, has a size, and lies inside the window. Returns its bounds.
pub fn visible(cx: &mut VisualTestContext, sel: &str) -> Bounds<Pixels> {
    let b = bounds(cx, sel).unwrap_or_else(|| panic!("control `{sel}` is not on screen"));
    let vp = cx.update(|window, _| window.viewport_size());
    assert!(
        b.size.width > gpui::px(1.) && b.size.height > gpui::px(1.),
        "control `{sel}` has no size: {b:?}"
    );
    let c = b.center();
    assert!(
        c.x >= gpui::px(0.) && c.y >= gpui::px(0.) && c.x <= vp.width && c.y <= vp.height,
        "control `{sel}` is outside the {vp:?} window: {b:?}"
    );
    b
}

/// Whether `sel` has been drawn in this window. gpui 0.2.2 never clears its selector map
/// between frames, so `false` is reliable only for a control that was never drawn; to
/// check that something disappeared, assert on the view's state instead.
pub fn shown(cx: &mut VisualTestContext, sel: &str) -> bool {
    bounds(cx, sel).is_some()
}

/// Click the middle of `sel` (after checking it is visible).
pub fn click(cx: &mut VisualTestContext, sel: &str) {
    let b = visible(cx, sel);
    cx.simulate_click(b.center(), Modifiers::default());
    cx.run_until_parked();
}

/// Right-click the middle of `sel` (context menus).
pub fn right_click(cx: &mut VisualTestContext, sel: &str) {
    let b = visible(cx, sel);
    cx.simulate_mouse_down(b.center(), gpui::MouseButton::Right, Modifiers::default());
    cx.simulate_mouse_up(b.center(), gpui::MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
}

/// Click into `sel` to focus it, select everything and type `text` over it.
pub fn type_into(cx: &mut VisualTestContext, sel: &str, text: &str) {
    click(cx, sel);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_input(text);
    cx.run_until_parked();
}

/// Opt-in live-service suite (`RIGEL_TEST_SERVICES=1`). The live tests are `#[ignore]`d;
/// asked for without the stack they fail rather than pass unrun (RIGEL-AUDIT-021).
pub fn live(test: &str) -> bool {
    assert!(
        std::env::var("RIGEL_TEST_SERVICES").as_deref() == Ok("1"),
        "{test}: set RIGEL_TEST_SERVICES=1 with the testenv stack running"
    );
    true
}

/// A service address from the environment, or its testenv default.
pub fn svc(var: &str, default: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| default.to_owned())
}

/// Run the command palette entry whose title starts with `title` (what a user picks).
pub fn palette(view: &gpui::Entity<crate::app::AppView>, cx: &mut VisualTestContext, title: &str) {
    let cmd = crate::palette::COMMANDS
        .iter()
        .find(|c| c.title.starts_with(title))
        .unwrap_or_else(|| panic!("the palette has no `{title}`"));
    cx.update(|window, app| view.update(app, |v, cx| (cmd.run)(v, window, cx)));
    cx.run_until_parked();
}

/// A TCP port nothing listens on (for "server down" cases).
pub fn closed_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    port
}
