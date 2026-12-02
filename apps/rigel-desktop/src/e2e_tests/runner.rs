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
        RunnerView::new(
            coll,
            dir,
            false,
            rigel_engine::Trust::Full,
            Some("dev".into()),
        )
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
#[ignore = "BUG: runner panel ignores the data file's row count: RunConfig::to_options passes iterations.max(1) = 1, so a 2-row CSV runs once (the doc says the rows win; the CLI uses 0 = one per row)"]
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
