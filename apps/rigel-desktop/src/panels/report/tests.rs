//! The report sheet in a real window: opened from the menu action and the
//! palette, the preview is exactly what is shared, the link is prefilled and
//! scrubbed (never opened in tests), and the crash banner flow.

use gpui::TestAppContext;
use rigel_diag::issue::Kind;

use crate::e2e_tests::{Collection, open_app};

fn query(url: &str) -> Vec<(String, String)> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn get<'a>(q: &'a [(String, String)], k: &str) -> Option<&'a str> {
    q.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
}

#[gpui::test]
async fn report_action_opens_the_sheet_and_escape_closes_it(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, vcx) = open_app(cx, &c.dir);
    vcx.dispatch_action(crate::actions::ReportProblem);
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.report.sheet.is_some()));
    vcx.dispatch_action(crate::actions::Escape);
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.report.sheet.is_none()));
    // The palette lists both entries.
    let titles: Vec<&str> = crate::palette::COMMANDS.iter().map(|c| c.title).collect();
    assert!(titles.contains(&"Report a problem…"));
    assert!(titles.contains(&"Request a feature…"));
}

#[gpui::test]
async fn open_on_github_builds_a_scrubbed_prefilled_link(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, vcx) = open_app(cx, &c.dir);
    rigel_diag::log::error("Cannot send: https://api.example.com/x?api_key=SEKRET99");
    view.update_in(vcx, |v, w, cx| v.open_report(Kind::Bug, false, w, cx));
    let sheet = view.read_with(vcx, |v, _| v.report.sheet.clone().unwrap());
    // The scrubber's home folder: HOME, or USERPROFILE on Windows (which has no HOME).
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| "/nonexistent-home".into());
    sheet.update_in(vcx, |s, w, cx| {
        s.fill(
            "Send hangs",
            &format!("Token ghp_aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5 in {home}/proj"),
            "1. Send",
            w,
            cx,
        );
        s.set_preview_open(true, cx);
    });
    let preview = sheet.read_with(vcx, |s, _| s.preview_text());
    assert!(preview.starts_with("App: rigel-desktop "), "{preview}");
    assert!(preview.contains("Screen: "));
    assert!(!preview.contains("SEKRET99"), "{preview}");
    sheet.update(vcx, |s, cx| s.open_on_github(cx));
    vcx.run_until_parked();
    let url = sheet.read_with(vcx, |s, _| s.last_url.clone().unwrap());
    assert!(
        url.starts_with("https://github.com/manish59/rigel/issues/new?")
            || url.contains("/issues/new?")
    );
    let q = query(&url);
    assert_eq!(get(&q, "template"), Some("bug_report.yml"));
    assert_eq!(get(&q, "title"), Some("Send hangs"));
    assert_eq!(get(&q, "component"), Some("Desktop app"));
    let desc = get(&q, "description").unwrap();
    assert!(!desc.contains("ghp_"), "{desc}");
    assert!(desc.ends_with("in ~/proj"), "{desc}");
    // The diagnostics sent are exactly the preview.
    assert_eq!(get(&q, "diagnostics"), Some(preview.as_str()));
    assert!(!url.contains("SEKRET99"));
    // The sheet closed and a toast says what happened.
    assert!(view.read_with(vcx, |v, _| v.report.sheet.is_none()));
    assert!(view.read_with(vcx, |v, _| v.toast.is_some()));
}

#[gpui::test]
async fn unticking_diagnostics_sends_none(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, vcx) = open_app(cx, &c.dir);
    view.update_in(vcx, |v, w, cx| v.open_report(Kind::Feature, false, w, cx));
    let sheet = view.read_with(vcx, |v, _| v.report.sheet.clone().unwrap());
    sheet.update_in(vcx, |s, w, cx| {
        s.fill("Dark mode", "Too bright", "", w, cx);
        s.set_include(false, cx);
    });
    assert_eq!(sheet.read_with(vcx, |s, _| s.preview_text()), "");
    sheet.update(vcx, |s, cx| s.open_on_github(cx));
    let url = sheet.read_with(vcx, |s, _| s.last_url.clone().unwrap());
    let q = query(&url);
    assert_eq!(get(&q, "template"), Some("feature_request.yml"));
    assert_eq!(get(&q, "problem"), Some("Too bright"));
    assert_eq!(get(&q, "diagnostics"), None);
}

#[gpui::test]
async fn crash_banner_report_prefills_and_marks_the_crash_handled(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, vcx) = open_app(cx, &c.dir);
    let dir = tempfile::tempdir().unwrap();
    let r = rigel_diag::crash::report("rigel-desktop", "boom at startup", None, None, None);
    let path = rigel_diag::crash::write(dir.path(), &r).unwrap();
    view.update(vcx, |v, cx| {
        v.report.crash = rigel_diag::crash::pending(dir.path());
        cx.notify();
    });
    vcx.run_until_parked();
    // Banner shows (rendered as an overlay) until Report is clicked.
    assert_eq!(view.update(vcx, |v, cx| v.render_report(cx).len()), 1);
    view.update_in(vcx, |v, w, cx| v.open_report(Kind::Bug, true, w, cx));
    let sheet = view.read_with(vcx, |v, _| v.report.sheet.clone().unwrap());
    let (title, preview) = sheet.read_with(vcx, |s, cx| (s.draft(cx).title, s.preview_text()));
    assert_eq!(title, "Crash: boom at startup");
    assert!(preview.contains("Message: boom at startup"), "{preview}");
    sheet.update(vcx, |s, cx| s.open_on_github(cx));
    vcx.run_until_parked();
    assert!(rigel_diag::crash::pending(dir.path()).is_none());
    assert!(rigel_diag::crash::read(&path).unwrap().handled);
    assert!(view.read_with(vcx, |v, _| v.report.crash.is_none()));
}

#[gpui::test]
async fn dismiss_hides_the_crash_for_good(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, vcx) = open_app(cx, &c.dir);
    let dir = tempfile::tempdir().unwrap();
    let r = rigel_diag::crash::report("rigel-desktop", "boom", None, None, None);
    rigel_diag::crash::write(dir.path(), &r).unwrap();
    view.update(vcx, |v, cx| {
        v.report.crash = rigel_diag::crash::pending(dir.path());
        v.dismiss_crash(cx);
    });
    assert!(rigel_diag::crash::pending(dir.path()).is_none());
    assert_eq!(view.update(vcx, |v, cx| v.render_report(cx).len()), 0);
}
