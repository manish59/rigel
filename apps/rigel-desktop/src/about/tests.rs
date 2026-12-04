//! About Rigel: the pure URL and label builders, and the dialog in a real
//! window (palette, menu action, status bar, welcome line, Esc, links).

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use rigel_update::Version;

use super::*;
use crate::app::AppView;
use crate::e2e_tests::{Collection, open_app, open_view};

#[test]
fn release_notes_url_points_at_the_tag_of_this_exact_version() {
    let v: Version = "0.9.0-beta.1".parse().unwrap();
    assert_eq!(
        release_notes_url(&v),
        "https://github.com/manish59/rigel/releases/tag/v0.9.0-beta.1"
    );
    let cur = Version::current();
    assert_eq!(
        release_notes_url(&cur),
        format!("https://github.com/manish59/rigel/releases/tag/v{cur}")
    );
    // The running version is the workspace version, verbatim.
    assert_eq!(cur.to_string(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn version_label_and_build_line() {
    let v: Version = "1.2.3".parse().unwrap();
    assert_eq!(version_label(&v), "v1.2.3");
    assert_eq!(
        version_label(&Version::current()),
        format!("v{}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(
        build_line("0.9.0-beta.1", "0123456789abcdef", "macos", "aarch64"),
        "Rigel 0.9.0-beta.1 (0123456789) macos/aarch64"
    );
    assert_eq!(short_commit("unknown"), "unknown");
}

#[test]
fn pre_label_names_the_prerelease_kind() {
    assert_eq!(pre_label("0.9.0-beta.1").as_deref(), Some("Beta"));
    assert_eq!(pre_label("1.0.0-alpha").as_deref(), Some("Alpha"));
    assert_eq!(pre_label("1.0.0-rc.2").as_deref(), Some("RC"));
    assert_eq!(pre_label("1.0.0"), None);
    assert_eq!(pre_label("1.0.0+build.5"), None);
}

#[test]
fn links_are_the_project_repository() {
    assert_eq!(REPO_URL, "https://github.com/manish59/rigel");
    assert_eq!(
        LICENSE_URL,
        "https://github.com/manish59/rigel/blob/main/LICENSE"
    );
}

fn is_open(view: &Entity<AppView>, cx: &mut VisualTestContext) -> bool {
    view.read_with(cx, |v, _| v.about.is_some())
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let b = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("no element {id}"));
    cx.simulate_click(b.center(), Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
async fn palette_about_opens_the_dialog_with_version_and_commit(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    let cmd = crate::palette::COMMANDS
        .iter()
        .find(|c| c.title == "About Rigel")
        .expect("palette lists About Rigel");
    cx.update(|window, app| view.update(app, |v, cx| (cmd.run)(v, window, cx)));
    cx.run_until_parked();
    let info = view.read_with(cx, |v, _| v.about.as_ref().map(|a| a.info.clone()));
    let info = info.expect("About is open");
    assert_eq!(info.version, Version::current().to_string());
    assert_eq!(info.commit, short_commit(rigel_diag::COMMIT));
    assert_eq!(
        info.release_url,
        format!(
            "https://github.com/manish59/rigel/releases/tag/v{}",
            Version::current()
        )
    );
    assert!(info.copy_line().starts_with(&format!(
        "Rigel {} ({}) ",
        Version::current(),
        short_commit(rigel_diag::COMMIT)
    )));
    // The version row and the commit are on screen.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("about-version").is_some());
    assert!(cx.debug_bounds("about-commit").is_some());

    // Esc closes it.
    cx.dispatch_action(crate::actions::Escape);
    cx.run_until_parked();
    assert!(!is_open(&view, cx));
}

#[gpui::test]
async fn menu_action_opens_and_buttons_work(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    cx.dispatch_action(crate::actions::ShowAbout);
    cx.run_until_parked();
    assert!(is_open(&view, cx));

    // Release notes opens this version's release page (recorded, never opened in tests).
    click(cx, "about-release-notes");
    let last = view.read_with(cx, |v, _| v.about.as_ref().and_then(|a| a.last_url.clone()));
    assert_eq!(last, Some(release_notes_url(&Version::current())));
    click(cx, "about-github");
    let last = view.read_with(cx, |v, _| v.about.as_ref().and_then(|a| a.last_url.clone()));
    assert_eq!(last.as_deref(), Some(REPO_URL));

    // Copy puts the build line on the clipboard.
    click(cx, "about-copy");
    let clip = cx.update(|_, app| app.read_from_clipboard().and_then(|c| c.text()));
    let expected = view.read_with(cx, |v, _| v.about.as_ref().unwrap().info.copy_line());
    assert_eq!(clip.as_deref(), Some(expected.as_str()));
    assert!(view.read_with(cx, |v, _| v.about.as_ref().unwrap().copied));

    // Report a problem hands over to the existing report sheet.
    click(cx, "about-report");
    assert!(!is_open(&view, cx));
    assert!(view.read_with(cx, |v, _| v.report.sheet.is_some()));
    cx.dispatch_action(crate::actions::Escape);
    cx.run_until_parked();

    // Check for updates opens Settings (Updates section).
    cx.dispatch_action(crate::actions::ShowAbout);
    cx.run_until_parked();
    click(cx, "about-updates");
    assert!(!is_open(&view, cx));
    assert_eq!(
        view.read_with(cx, |v, _| v.tools.open),
        Some(crate::panels::host::Tool::AppSettings)
    );
    cx.dispatch_action(crate::actions::Escape);
    cx.run_until_parked();

    // Close button.
    cx.dispatch_action(crate::actions::ShowAbout);
    cx.run_until_parked();
    click(cx, "about-close");
    assert!(!is_open(&view, cx));
}

#[gpui::test]
async fn status_bar_label_shows_the_version_and_opens_about(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    assert_eq!(
        version_label(&Version::current()),
        format!("v{}", Version::current())
    );
    click(cx, "status-version");
    assert!(is_open(&view, cx));
}

#[gpui::test]
async fn welcome_version_line_opens_about(cx: &mut TestAppContext) {
    let (view, cx) = open_view(cx, |window, cx| AppView::new(window, cx, None, true));
    assert!(view.read_with(cx, |v, _| v.ws.is_none()));
    click(cx, "welcome-version");
    assert!(is_open(&view, cx));
    cx.dispatch_action(crate::actions::Escape);
    cx.run_until_parked();
    assert!(!is_open(&view, cx));
}
