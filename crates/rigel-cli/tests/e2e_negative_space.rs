//! Negative space: ways a broken server or a broken test could still look green.
//! Each test states the behaviour that should hold; the ones that do not are
//! `#[ignore = "BUG: ..."]` and listed in `docs/tasks/wave8.md`.

mod common;

use common::{Coll, request};
use rigel_testkit::fixture::Fixture;

#[test]
fn an_async_test_that_rejects_is_reported_red() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("t", &request("GET", "/echo", "", "pm.test('rejects', async () => { await Promise.resolve(); throw new Error('async boom'); });"));
    c.assert_fails_correctly(&app.url(), &[], "rejects", "async boom");
}

#[test]
fn a_test_returning_a_rejected_promise_is_red() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request(
            "GET",
            "/echo",
            "",
            "pm.test('rejected promise', () => Promise.reject(new Error('rp boom')));",
        ),
    );
    c.assert_fails_correctly(&app.url(), &[], "rejected promise", "rp boom");
}

#[test]
#[ignore = "BUG: an unhandled promise rejection after the test bodies (Promise.reject outside pm.test) is swallowed and the run is green"]
fn an_unhandled_error_after_the_test_body_is_not_swallowed() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request(
            "GET",
            "/echo",
            "",
            "pm.test('ok', () => {});\nPromise.reject(new Error('floating rejection'));",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(
        run.code(),
        1,
        "an unhandled rejection in a script must not be green:\n{}",
        run.text()
    );
}

#[test]
fn a_script_with_a_syntax_error_fails_the_run() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request("GET", "/echo", "", "pm.test('x', () => {  // never closed"),
    );
    assert_eq!(c.run_at(&app.url(), &[]).code(), 1);
}

#[test]
#[ignore = "BUG: `rigel run --folder no-such-folder` runs nothing and exits 0 (should be an error)"]
fn selecting_a_folder_that_does_not_exist_is_an_error_not_a_green_empty_run() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("t", &request("GET", "/echo", "", "pm.test('x', () => {});"));
    let run = c.run_at(&app.url(), &["--folder", "no-such-folder"]);
    assert_ne!(
        run.code(),
        0,
        "nothing ran, yet the exit code is {}:\n{}",
        run.code(),
        run.text()
    );
}

#[test]
#[ignore = "BUG: `rigel run -d empty.csv` (header only) runs nothing and exits 0 (should be an error)"]
fn an_empty_data_file_is_an_error_not_a_green_empty_run() {
    let app = Fixture::start();
    let c = Coll::new();
    c.file("empty.csv", "a,b\n");
    c.req("t", &request("GET", "/echo", "", "pm.test('x', () => {});"));
    let f = c.path().join("empty.csv");
    let run = c.run_at(&app.url(), &["-d", f.to_str().unwrap()]);
    assert_ne!(
        run.code(),
        0,
        "a data file without rows ran nothing:\n{}",
        run.text()
    );
}

#[test]
fn a_missing_data_file_is_an_error() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("t", &request("GET", "/echo", "", "pm.test('x', () => {});"));
    assert_ne!(c.run_at(&app.url(), &["-d", "/no/such/file.csv"]).code(), 0);
}

#[test]
fn a_request_to_a_broken_server_with_assertions_cannot_be_green() {
    // 500, an empty body and a non-JSON body each fail a body assertion.
    let app = Fixture::start();
    for (path, what) in [
        ("/status/500", "500"),
        ("/empty", "empty body"),
        ("/text", "non-JSON body"),
    ] {
        let c = Coll::new();
        c.req("t", &request("GET", path, "", "pm.test('has users', () => pm.expect(pm.response.json().users).to.have.length.above(0));"));
        let run = c.run_at(&app.url(), &[]);
        assert_eq!(
            run.code(),
            1,
            "{what} must not pass a body assertion:\n{}",
            run.text()
        );
    }
}

#[test]
fn a_request_without_any_test_is_green_even_when_the_server_answers_500() {
    // Documented behaviour (no assertion, no failure); the report still shows the 500.
    let app = Fixture::start();
    let c = Coll::new();
    c.req("t", &request("GET", "/status/500", "", ""));
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(
        run.result("t")["status"],
        500,
        "the 500 is visible in the report"
    );
    assert_eq!(run.code(), 0);
}

#[test]
fn python_top_level_assert_failure_is_red() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request("GET", "/echo", "", "").replace(
            "[scripts.tests]\ncode = '''\n\n'''\n",
            "[scripts.tests]\nlang = \"python\"\ncode = '''\nassert pm.response.status == 404\n'''\n",
        ),
    );
    assert_eq!(c.run_at(&app.url(), &[]).code(), 1);
}

#[test]
fn a_failing_setup_hook_fails_the_run() {
    let app = Fixture::start();
    let c = Coll::with_meta("\n[scripts.setup]\ncode = 'throw new Error(\"setup broke\")'\n");
    c.req("t", &request("GET", "/echo", "", "pm.test('x', () => {});"));
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(run.code(), 1, "{}", run.text());
}

#[test]
fn a_redirect_loop_fails_instead_of_hanging_or_passing() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request(
            "GET",
            "/redirect-to?to=/redirect-to",
            "",
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(run.code(), 1, "{}", run.text());
}
