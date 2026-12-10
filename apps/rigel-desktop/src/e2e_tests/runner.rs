//! The Collection Runner panel: options, streamed results, red/green counts.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::TestAppContext;
use rigel_testkit::fixture::Fixture;

use super::{Collection, open_view, wait_until};
use crate::panels::runner::RunnerView;
use crate::panels::runner::model::RunPhase;

const STATUS_200: &str = "pm.test('check', () => pm.response.to.have.status(200));";

struct Outcome {
    requests: usize,
    passed: usize,
    failed: usize,
    errors: Vec<String>,
    phase: RunPhase,
}

#[allow(clippy::too_many_arguments)]
fn run(
    cx: &mut TestAppContext,
    c: &Collection,
    app: &Fixture,
    only: Option<&str>,
    iterations: u32,
    bail: bool,
    data: Option<PathBuf>,
) -> Outcome {
    c.env("dev", &[("base", &app.url())]);
    let coll = Arc::new(rigel_model::fs::load_collection(&c.dir).unwrap());
    let dir = c.dir.clone();
    let (view, vcx) = open_view(cx, move |_, _| {
        RunnerView::new(coll, dir, rigel_engine::Trust::Full, Some("dev".into()))
    });
    let only = only.map(str::to_owned);
    view.update(vcx, |v, cx| {
        v.e2e_configure(only.as_deref(), Some("dev"), iterations, 0, bail, data);
        v.e2e_start(cx);
    });
    wait_until(vcx, "run to finish", |c| {
        view.read_with(c, |v, _| {
            !matches!(v.e2e_state().phase, RunPhase::Running | RunPhase::Idle)
        })
    });
    view.read_with(vcx, |v, _| {
        let s = v.e2e_state();
        let tests: Vec<_> = s.results.iter().flat_map(|r| r.tests.iter()).collect();
        Outcome {
            requests: s.results.len(),
            passed: tests.iter().filter(|t| t.error.is_none()).count(),
            failed: tests.iter().filter(|t| t.error.is_some()).count(),
            errors: tests.iter().filter_map(|t| t.error.clone()).collect(),
            phase: s.phase.clone(),
        }
    })
}

/// A step uses a name no earlier step passes and the environment lacks: the runner asks
/// before anything is sent ("`order_id` is used in step 2 but nothing gives it a value").
#[gpui::test]
async fn runner_names_a_value_nothing_gives(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    let first = c.request("create", "POST", "/echo", "", "");
    c.request("get", "GET", "/echo?id={{order_id}}", "", "");
    c.env("dev", &[("base", &app.url())]);
    let coll = Arc::new(rigel_model::fs::load_collection(&c.dir).unwrap());
    let dir = c.dir.clone();
    let (view, vcx) = open_view(cx, move |_, _| {
        RunnerView::new(coll, dir, rigel_engine::Trust::Full, Some("dev".into()))
    });
    view.update(vcx, |v, cx| {
        v.e2e_configure(None, Some("dev"), 1, 0, false, None);
        v.e2e_start(cx);
    });
    wait_until(vcx, "the question", |c| {
        view.read_with(c, |v, _| !v.e2e_unset().is_empty())
    });
    assert_eq!(
        view.read_with(vcx, |v, _| v.e2e_unset()),
        vec![(
            "`order_id` is used in step 2 but nothing gives it a value".to_owned(),
            Some(first)
        )]
    );
    assert!(app.requests().is_empty(), "nothing ran");
    view.update(vcx, |v, cx| v.e2e_run_anyway(cx));
    wait_until(vcx, "the run", |c| {
        view.read_with(c, |v, _| {
            !matches!(v.e2e_state().phase, RunPhase::Running | RunPhase::Idle)
        })
    });
    assert_eq!(app.requests().len(), 2);
}

#[gpui::test]
async fn runner_all_green_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.request("a", "GET", "/echo?n=1", "", STATUS_200);
    c.request("b", "GET", "/echo?n=2", "", STATUS_200);
    let o = run(cx, &c, &app, None, 1, false, None);
    assert_eq!((o.requests, o.passed, o.failed), (2, 2, 0));
    assert_eq!(o.phase, RunPhase::Finished);
}

#[gpui::test]
async fn runner_failure_is_counted_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.request("a", "GET", "/status/200", "", STATUS_200);
    c.request("b", "GET", "/status/500", "", STATUS_200);
    let o = run(cx, &c, &app, None, 1, false, None);
    assert_eq!((o.requests, o.passed, o.failed), (2, 1, 1));
    assert!(
        o.errors.iter().any(|e| e.contains("but got 500")),
        "{:?}",
        o.errors
    );
    assert_eq!(o.phase, RunPhase::Finished);
}

/// The panel header names the project and environment; after a run, "What this tests"
/// (the plain-English summary) sits above the results and expands to one line per check.
#[gpui::test]
async fn runner_shows_project_env_and_what_this_tests(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.request("a", "GET", "/echo?n=1", "", STATUS_200);
    c.request("b", "GET", "/echo?n=2", "", "");
    c.env("dev", &[("base", &app.url())]);
    let coll = Arc::new(rigel_model::fs::load_collection(&c.dir).unwrap());
    let dir = c.dir.clone();
    let (view, vcx) = open_view(cx, move |_, _| {
        RunnerView::new(coll, dir, rigel_engine::Trust::Full, Some("dev".into()))
    });
    view.read_with(vcx, |v, _| assert_eq!(v.scope_label(), "t / dev"));
    assert!(vcx.debug_bounds("runner-scope").is_some());
    assert!(
        vcx.debug_bounds("runner-plain").is_none(),
        "nothing ran yet"
    );
    view.update(vcx, |v, cx| {
        v.e2e_configure(None, Some("dev"), 1, 0, false, None);
        v.e2e_start(cx);
    });
    wait_until(vcx, "the summary", |c| {
        view.read_with(c, |v, _| {
            v.e2e_plain().is_some() && v.e2e_state().phase == RunPhase::Finished
        })
    });
    view.read_with(vcx, |v, _| {
        let sum = v.e2e_plain().unwrap();
        assert_eq!(sum.steps.len(), 2);
        assert_eq!(sum.checks, 1, "{}", sum.to_text());
        assert_eq!(sum.unchecked_steps, 1, "{}", sum.to_text());
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("runner-plain-toggle").is_some());
    assert!(vcx.debug_bounds("runner-plain-rows").is_none(), "collapsed");
    view.update(vcx, |v, cx| v.e2e_toggle_plain(cx));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("runner-plain-rows").is_some());
}

#[gpui::test]
async fn runner_iterations_pass(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.request("a", "GET", "/echo", "", STATUS_200);
    let o = run(cx, &c, &app, None, 3, false, None);
    assert_eq!((o.requests, o.passed), (3, 3));
    assert_eq!(app.requests().len(), 3);
}

#[gpui::test]
async fn runner_bail_stops_at_first_failure_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.request("a", "GET", "/status/500", "", STATUS_200);
    c.request("b", "GET", "/echo", "", STATUS_200);
    let o = run(cx, &c, &app, None, 1, true, None);
    assert_eq!((o.requests, o.failed), (1, 1));
    assert_eq!(
        app.requests().len(),
        1,
        "the second request must not be sent"
    );
}

fn data_collection(c: &mut Collection) -> std::path::PathBuf {
    let f = c.file("d.csv", "code,want\n200,200\n500,200\n");
    c.request(
        "a",
        "GET",
        "/status/{{code}}",
        "",
        "pm.test('check', () => pm.expect(pm.response.code).to.equal(Number(pm.iterationData.get('want'))));",
    );
    f
}

#[gpui::test]
async fn runner_data_file_with_matching_iterations_passes_and_mismatch_fails_correctly(
    cx: &mut TestAppContext,
) {
    let app = Fixture::start();
    let mut c = Collection::new();
    let f = data_collection(&mut c);
    // Iterations set to the row count: row 1 is green, row 2 (500 vs want 200) is red.
    let o = run(cx, &c, &app, None, 2, false, Some(f));
    assert_eq!((o.requests, o.passed, o.failed), (2, 1, 1));
    assert!(
        o.errors.iter().any(|e| e.contains("expected")),
        "{:?}",
        o.errors
    );
}

#[gpui::test]
async fn runner_data_file_rows_drive_the_iterations(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    let f = data_collection(&mut c);
    let o = run(cx, &c, &app, None, 1, false, Some(f));
    assert_eq!((o.requests, o.passed, o.failed), (2, 1, 1));
}

#[gpui::test]
async fn runner_folder_selection_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.file("one/folder.toml", "name = \"one\"\n");
    c.file(
        "one/001-x.req.toml",
        "name = \"x\"\nmethod = \"GET\"\nurl = \"{{base}}/echo?x=1\"\n[scripts.tests]\ncode = '''\npm.test('check', () => pm.response.to.have.status(200));\n'''\n",
    );
    c.request("y", "GET", "/echo?y=1", "", STATUS_200);
    let o = run(cx, &c, &app, Some("one"), 1, false, None);
    assert_eq!(o.requests, 1);
    assert_eq!(app.last().query, "x=1");
}

/// Right-click a folder ▸ "Run folder…" opens the runner on it; the Folder dropdown lists
/// the whole collection and every folder (nested ones deeper); right-click the empty
/// sidebar ▸ "Run collection…" opens it on the whole collection (QA H1.5).
#[gpui::test]
async fn run_folder_from_the_sidebar_menu(cx: &mut TestAppContext) {
    use super::qa_ui::{click, right_click, visible};
    let mut c = Collection::new();
    c.file("one/folder.toml", "name = \"One\"\n");
    c.file(
        "one/001-x.req.toml",
        "name = \"x\"\nmethod = \"GET\"\nurl = \"http://127.0.0.1:9/x\"\n",
    );
    c.file("one/two/folder.toml", "name = \"Two\"\n");
    c.file(
        "one/two/001-y.req.toml",
        "name = \"y\"\nmethod = \"GET\"\nurl = \"http://127.0.0.1:9/y\"\n",
    );
    c.request("top", "GET", "/top", "", "");
    // `{{base}}` has a value, so the missing-value check lets the run start.
    c.env("local", &[("base", "http://127.0.0.1:9")]);
    let (view, vcx) = super::open_app(cx, &c.dir);
    wait_until(vcx, "the tree", |c| {
        view.read_with(c, |v, _| v.rows.iter().any(|r| r.path.as_ref() == "one"))
    });
    let menu_ix = |view: &gpui::Entity<crate::app::AppView>,
                   vcx: &mut gpui::VisualTestContext,
                   label: &str| {
        view.read_with(vcx, |v, _| {
            let m = v.menu.as_ref().expect("a context menu is open");
            crate::chrome::menu_items(&m.target, v)
                .iter()
                .position(|(n, _, _)| n == label)
                .unwrap_or_else(|| panic!("no {label} in the menu"))
        })
    };
    let row = view.read_with(vcx, |v, _| {
        v.rows
            .iter()
            .position(|r| r.path.as_ref() == "one")
            .unwrap()
    });
    right_click(vcx, &format!("row-{row}"));
    let i = menu_ix(&view, vcx, "Run folder…");
    click(vcx, &format!("ctx-{i}"));
    let runner = |view: &gpui::Entity<crate::app::AppView>, c: &mut gpui::VisualTestContext| {
        view.read_with(c, |v, _| v.tools.qa_runner())
    };
    wait_until(vcx, "the runner on One", |c| {
        runner(&view, c)
            .is_some_and(|r| r.read_with(c, |r, _| r.qa_state().1.as_deref() == Some("one")))
    });
    let r = runner(&view, vcx).unwrap();
    assert_eq!(
        r.read_with(vcx, |r, _| r.folder_list()),
        vec![
            (None, "Whole project".to_owned(), 0),
            (None, "e2e".to_owned(), 1),
            (Some("one".to_owned()), "One".to_owned(), 2),
            (Some("one/two".to_owned()), "Two".to_owned(), 3),
        ]
    );
    // The dropdown: open it, every entry drawn, nested entries indented further.
    click(vcx, "run-folder");
    assert!(r.read_with(vcx, |r, _| r.folder_menu_open()));
    for i in 0..4 {
        visible(vcx, &format!("run-folder-opt-{i}"));
    }
    click(vcx, "run-folder-opt-3");
    assert_eq!(
        r.read_with(vcx, |r, _| (r.qa_state().1, r.folder_menu_open())),
        (Some("one/two".to_owned()), false)
    );
    click(vcx, "run-folder");
    click(vcx, "run-folder-opt-0");
    assert_eq!(r.read_with(vcx, |r, _| r.qa_state().1), None);
    // Close it; right-click the empty sidebar below the rows: Run project….
    // Run, by click: the clicked Run button keeps the keyboard focus through the run (it
    // was replaced by Stop while running, which dropped the focus: QA H1.5).
    click(vcx, "run-start");
    wait_until(vcx, "the run to finish", |c| {
        r.read_with(c, |r, _| {
            !matches!(r.qa_state().0, RunPhase::Running | RunPhase::Idle)
        })
    });
    assert!(
        vcx.update(|w, cx| w.focused(cx).is_some()),
        "something still has the keyboard focus after the run"
    );
    // The keyboard still works after the menu and dropdown clicks: ⌥⌘R closes the runner.
    vcx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-alt-r"
    } else {
        "ctrl-alt-r"
    });
    wait_until(vcx, "the runner to close", |c| runner(&view, c).is_none());
    let body = visible(vcx, "sidebar-body");
    let at = gpui::point(body.center().x, body.bottom() - gpui::px(20.));
    vcx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::default());
    vcx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::default());
    vcx.run_until_parked();
    let i = menu_ix(&view, vcx, "Run project…");
    click(vcx, &format!("ctx-{i}"));
    wait_until(vcx, "the runner on the whole project", |c| {
        runner(&view, c).is_some_and(|r| r.read_with(c, |r, _| r.qa_state().1.is_none()))
    });
}
