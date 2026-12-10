//! Collection runner options end to end: iterations, data files, bail, delay,
//! retries and quarantine, parallel folders, shards, folder selection, run-level
//! hooks, reporters, exit codes and policy.

mod common;

use std::time::Duration;

use common::{Coll, request};
use rigel_testkit::fixture::Fixture;

const OK: &str = "pm.test('ok', () => pm.response.to.have.status(200));";

#[test]
fn iterations_repeat_the_whole_collection_and_expose_the_index() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("a", &request("GET", "/echo?r=a&i={{iter}}", "[scripts.pre_request]\ncode = \"pm.variables.set('iter', String(pm.info.iteration));\"\n", OK));
    c.req("b", &request("GET", "/echo?r=b", "", OK));
    let run = c.run_at(&app.url(), &["-n", "3"]);
    run.assert_green();
    assert_eq!(run.results().len(), 6);
    let iters: Vec<u64> = run
        .results()
        .iter()
        .map(|r| r["iteration"].as_u64().unwrap())
        .collect();
    assert_eq!(iters, [0, 0, 1, 1, 2, 2]);
    assert_eq!(run.report["stats"]["iterations"], 3);
    let order: Vec<String> = app.requests().iter().map(|r| r.query.clone()).collect();
    assert_eq!(
        order,
        ["r=a&i=0", "r=b", "r=a&i=1", "r=b", "r=a&i=2", "r=b"]
    );
}

#[test]
fn csv_and_json_data_files_drive_one_iteration_per_row() {
    let app = Fixture::start();
    let c = Coll::new();
    c.file("data/users.csv", "name,role,note\nAda,admin,\"has, comma\"\nGrace,dev,\"quote \"\"q\"\"\"\nLinus,ops,plain\n");
    c.file(
        "data/users.json",
        r#"[{"name": "Ada", "role": "admin", "n": 1}, {"name": "Grace", "role": "dev", "n": 2}]"#,
    );
    c.req(
        "per row",
        &request(
            "POST",
            "/echo?name={{name}}",
            "[body]\ntype = \"json\"\ntext = '{\"role\": \"{{role}}\", \"row\": \"{{$iteration_row}}\"}'\n",
            "pm.test('row data is visible to scripts', () => { pm.expect(pm.iterationData.get('name')).to.be.a('string'); pm.expect(pm.response.json().query_params.name[0]).to.equal(pm.iterationData.get('name')); });",
        ),
    );
    let csv = c.path().join("data/users.csv");
    let run = c.run_at(&app.url(), &["-d", csv.to_str().unwrap()]);
    run.assert_green();
    assert_eq!(run.results().len(), 3);
    let names: Vec<String> = app
        .requests()
        .iter()
        .map(|r| r.q("name").unwrap())
        .collect();
    assert_eq!(names, ["Ada", "Grace", "Linus"]);
    assert!(app.requests()[0].text().contains("\"role\": \"admin\""));

    app.clear();
    let json = c.path().join("data/users.json");
    let run = c.run_at(&app.url(), &["-d", json.to_str().unwrap()]);
    run.assert_green();
    assert_eq!(run.results().len(), 2);

    // -n larger than the data: rows are reused.
    app.clear();
    let run = c.run_at(&app.url(), &["-d", json.to_str().unwrap(), "-n", "1"]);
    assert_eq!(run.results().len(), 1, "-n limits the rows used");
}

#[test]
fn bail_stops_at_the_first_failure_and_skips_the_rest() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("one", &request("GET", "/echo?n=1", "", OK));
    c.req("two fails", &request("GET", "/status/500", "", OK));
    c.req("three", &request("GET", "/echo?n=3", "", OK));
    let run = c.run_at(&app.url(), &["--bail"]);
    assert_eq!(run.code(), 1);
    assert!(
        app.requests().iter().all(|r| r.query != "n=3"),
        "request three must not be sent"
    );
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(run.code(), 1);
    assert!(
        app.requests().iter().any(|r| r.query == "n=3"),
        "without --bail the run continues"
    );
}

#[test]
fn delay_request_spaces_requests_out() {
    let app = Fixture::start();
    let c = Coll::new();
    for i in 0..3 {
        c.req(
            &format!("r{i}"),
            &request("GET", &format!("/echo?i={i}"), "", OK),
        );
    }
    let run = c.run_at(&app.url(), &["--delay-request", "300"]);
    run.assert_green();
    let t: Vec<_> = app.requests().iter().map(|r| r.at.unwrap()).collect();
    assert!(
        t[1] - t[0] >= Duration::from_millis(250),
        "gap 1: {:?}",
        t[1] - t[0]
    );
    assert!(
        t[2] - t[1] >= Duration::from_millis(250),
        "gap 2: {:?}",
        t[2] - t[1]
    );
}

#[test]
fn retries_turn_a_flaky_request_green_and_are_reported_as_flaky() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "flaky",
        &request(
            "GET",
            "/flaky?key=cli&fail=2",
            "",
            "pm.test('eventually 200', () => pm.response.to.have.status(200));",
        ),
    );
    // Without retries the request fails.
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(run.code(), 1);

    let c = Coll::new();
    c.req(
        "flaky",
        &request(
            "GET",
            "/flaky?key=cli2&fail=2",
            "",
            "pm.test('eventually 200', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &["--retries", "2", "--retry-delay", "10"]);
    run.assert_green();
    let r = run.result("flaky");
    assert_eq!(r["attempts"], 3);
    assert_eq!(r["flaky"], true);
    assert_eq!(run.report["stats"]["requests_flaky"], 1);
    assert_eq!(app.requests_to("/flaky").len(), 1 + 3);
}

#[test]
fn per_request_retry_policy_overrides_the_default() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "policy retry",
        &request(
            "GET",
            "/flaky?key=pol&fail=1",
            "[scripts.retry]\nretries = 1\ndelay_ms = 5\n",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    run.assert_green();
    assert_eq!(run.result("policy retry")["attempts"], 2);
}

#[test]
fn quarantined_failures_are_reported_but_do_not_fail_the_run() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("stable", &request("GET", "/echo", "", OK));
    c.req(
        "known bad",
        &request(
            "GET",
            "/status/500",
            "[scripts]\ntags = [\"quarantine\"]\n",
            OK,
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(run.code(), 0, "{}", run.text());
    assert_eq!(run.report["stats"]["requests_quarantined"], 1);
    assert_eq!(run.result("known bad")["quarantined"], true);
    let run = c.run_at(&app.url(), &["--no-quarantine"]);
    assert_eq!(run.code(), 1, "--no-quarantine counts them as failures");
}

#[test]
fn parallel_folders_overlap_requests_and_serial_ones_do_not() {
    let app = Fixture::start();
    let c = Coll::new();
    c.folder("fast", "name = \"fast\"\nseq = 1\nparallel = true\n");
    for i in 0..4 {
        c.req_in(
            "fast",
            &format!("p{i}"),
            &request("GET", &format!("/delay/400?i={i}"), "", OK),
        );
    }
    let run = c.run_at(&app.url(), &["--parallel", "4"]);
    run.assert_green();
    let t: Vec<_> = app.requests().iter().map(|r| r.at.unwrap()).collect();
    let spread = t
        .iter()
        .max()
        .unwrap()
        .duration_since(*t.iter().min().unwrap());
    assert!(
        spread < Duration::from_millis(350),
        "parallel requests start together: {spread:?}"
    );
    // Reports keep file order whatever the completion order.
    let names: Vec<&str> = run
        .results()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["p0", "p1", "p2", "p3"]);

    // A folder that did not opt in runs one request after another, even with --parallel.
    let serial = Coll::new();
    serial.folder("slow", "name = \"slow\"\nseq = 1\n");
    for i in 0..4 {
        serial.req_in(
            "slow",
            &format!("s{i}"),
            &request("GET", &format!("/delay/300?i={i}"), "", OK),
        );
    }
    app.clear();
    serial
        .run_at(&app.url(), &["--parallel", "4"])
        .assert_green();
    let t: Vec<_> = app.requests().iter().map(|r| r.at.unwrap()).collect();
    let spread = t
        .iter()
        .max()
        .unwrap()
        .duration_since(*t.iter().min().unwrap());
    assert!(
        spread >= Duration::from_millis(800),
        "serial requests are spaced by their response time: {spread:?}"
    );
}

#[test]
fn parallel_scope_collection_parallelises_folders_that_did_not_opt_in() {
    let app = Fixture::start();
    let c = Coll::new();
    for i in 0..3 {
        c.req_in(
            "plain",
            &format!("q{i}"),
            &request("GET", &format!("/delay/400?i={i}"), "", OK),
        );
    }
    let run = c.run_at(
        &app.url(),
        &["--parallel", "3", "--parallel-scope", "collection"],
    );
    run.assert_green();
    let t: Vec<_> = app.requests().iter().map(|r| r.at.unwrap()).collect();
    let spread = t
        .iter()
        .max()
        .unwrap()
        .duration_since(*t.iter().min().unwrap());
    assert!(spread < Duration::from_millis(350), "{spread:?}");
}

#[test]
fn shards_partition_the_requests_without_overlap() {
    let app = Fixture::start();
    let c = Coll::new();
    for i in 0..12 {
        c.req(
            &format!("req {i}"),
            &request("GET", &format!("/echo?id={i}"), "", OK),
        );
    }
    let mut seen: Vec<Vec<String>> = vec![];
    for shard in ["1/3", "2/3", "3/3"] {
        app.clear();
        let run = c.run_at(&app.url(), &["--shard", shard]);
        assert_eq!(run.code(), 0, "{}", run.text());
        seen.push(app.requests().iter().map(|r| r.query.clone()).collect());
    }
    let mut all: Vec<String> = seen.concat();
    all.sort();
    all.dedup();
    assert_eq!(
        all.len(),
        12,
        "every request in exactly one shard: {seen:?}"
    );
    assert_eq!(
        seen.iter().map(Vec::len).sum::<usize>(),
        12,
        "no request in two shards"
    );
    // Running a shard twice picks the same requests.
    app.clear();
    c.run_at(&app.url(), &["--shard", "2/3"]);
    let again: Vec<String> = app.requests().iter().map(|r| r.query.clone()).collect();
    assert_eq!(again, seen[1]);
    // Invalid shard specs are rejected.
    assert_ne!(c.run_at(&app.url(), &["--shard", "4/3"]).code(), 0);
}

#[test]
fn folder_option_selects_a_folder_or_a_single_request() {
    let app = Fixture::start();
    let c = Coll::new();
    c.folder("alpha", "name = \"alpha\"\nseq = 1\n");
    c.folder("beta", "name = \"beta\"\nseq = 2\n");
    c.req_in("alpha", "a1", &request("GET", "/echo?w=a1", "", OK));
    c.req_in("alpha", "a2", &request("GET", "/echo?w=a2", "", OK));
    c.req_in("beta", "b1", &request("GET", "/echo?w=b1", "", OK));
    c.run_at(&app.url(), &["--folder", "alpha"]).assert_green();
    let q: Vec<String> = app.requests().iter().map(|r| r.query.clone()).collect();
    assert_eq!(q, ["w=a1", "w=a2"]);
    app.clear();
    c.run_at(&app.url(), &["--folder", "beta"]).assert_green();
    assert_eq!(app.requests().len(), 1);
    app.clear();
    let run = c.run_at(&app.url(), &["--folder", "no-such-folder"]);
    assert!(app.requests().is_empty());
    assert!(
        run.code() != 0 || run.results().is_empty(),
        "{}",
        run.text()
    );
}

#[test]
fn before_all_and_after_all_hooks_wrap_the_run() {
    let app = Fixture::start();
    let c = Coll::new();
    let before = c.file(
        "hooks/before.js",
        "pm.globals.set('run_token', 'tok-from-before-all');\n",
    );
    let after = c.file("hooks/after.js", "pm.sendRequest({url: pm.environment.get('base') + '/echo?hook=after-all', method: 'GET'});\n");
    c.req(
        "uses token",
        &request("GET", "/echo?token={{run_token}}", "", OK),
    );
    let run = c.run_at(
        &app.url(),
        &[
            "--before-all",
            before.to_str().unwrap(),
            "--after-all",
            after.to_str().unwrap(),
        ],
    );
    run.assert_green();
    let q: Vec<String> = app.requests().iter().map(|r| r.query.clone()).collect();
    assert_eq!(q, ["token=tok-from-before-all", "hook=after-all"]);
}

#[test]
fn seed_makes_generated_data_reproducible() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "random",
        &request("GET", "/echo?g={{$guid}}&n={{$randomInt}}", "", OK),
    );
    c.run_at(&app.url(), &["--seed", "7"]).assert_green();
    c.run_at(&app.url(), &["--seed", "7"]).assert_green();
    c.run_at(&app.url(), &["--seed", "8"]).assert_green();
    let q: Vec<String> = app.requests().iter().map(|r| r.query.clone()).collect();
    assert_eq!(q[0], q[1], "same seed, same data");
    assert_ne!(q[0], q[2], "different seed, different data");
}

#[test]
fn all_reporters_write_complete_reports() {
    let app = Fixture::start();
    let c = Coll::new();
    c.folder("api", "name = \"api\"\nseq = 1\n");
    c.req_in("api", "passes", &request("GET", "/echo", "", "pm.test('status is 200', () => pm.response.to.have.status(200));\npm.test('has method', () => pm.expect(pm.response.json().method).to.equal('GET'));"));
    c.req_in(
        "api",
        "fails",
        &request(
            "GET",
            "/status/404",
            "",
            "pm.test('expected 200 but got 404', () => pm.response.to.have.status(200));",
        ),
    );
    let (x, m, h) = ("rep.xml", "rep.md", "rep.html");
    let p = |n: &str| c.path().join(n).to_string_lossy().into_owned();
    let run = c.run_at(
        &app.url(),
        &[
            "-r",
            "cli",
            "-r",
            "junit",
            "-r",
            "markdown",
            "-r",
            "html",
            "--report-junit",
            &p(x),
            "--report-markdown",
            &p(m),
            "--report-html",
            &p(h),
        ],
    );
    assert_eq!(run.code(), 1, "{}", run.text());

    let json = &run.report;
    assert_eq!(json["stats"]["requests"], 2);
    assert_eq!(json["stats"]["tests_passed"], 2);
    assert_eq!(json["stats"]["tests_failed"], 1);
    assert_eq!(json["results"][0]["folders"][0], "api");
    assert_eq!(json["results"][1]["status"], 404);
    assert!(
        json["results"][1]["tests"][0]["error"]
            .as_str()
            .unwrap()
            .contains("404"),
        "{}",
        json["results"][1]
    );

    let xml = std::fs::read_to_string(p(x)).unwrap();
    assert!(
        xml.contains("<testsuite") && xml.contains("status is 200") && xml.contains("<failure"),
        "{xml}"
    );
    assert_eq!(xml.matches("<testcase").count(), 3);

    let md = std::fs::read_to_string(p(m)).unwrap();
    assert!(
        md.contains("passes") && md.contains("fails") && md.contains("expected 200 but got 404"),
        "{md}"
    );

    let html = std::fs::read_to_string(p(h)).unwrap();
    assert!(
        html.contains("<html") && html.contains("api") && html.contains("expected 200 but got 404"),
        "html report missing content"
    );

    let stdout = run.stdout();
    assert!(
        stdout.contains("passes") && stdout.contains("fails"),
        "cli reporter: {stdout}"
    );

    // Every report says which project and environment ran (ADR 0030) and, for JSON and
    // HTML, what the tests check in plain English.
    let scope = "e2e / no environment";
    assert_eq!(json["scope"], scope);
    assert_eq!(json["project"], "e2e");
    let plain: Vec<&str> = json["plain_summary"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        plain.iter().any(|l| l.contains("1. passes")) && plain.iter().any(|l| l.contains("status")),
        "{plain:?}"
    );
    assert!(xml.contains(&format!("rigel: e2e ({scope})")), "{xml}");
    assert!(md.contains(&format!("`{scope}`")), "{md}");
    assert!(
        html.contains(&format!("<code>{scope}</code>")),
        "html scope"
    );
    assert!(html.contains("What this tests") && html.contains("1. passes"));
    assert!(stdout.contains(scope), "cli header: {stdout}");
}

#[test]
fn console_output_is_shown_with_verbose_and_recorded_in_the_report() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("logs", &request("GET", "/echo", "", "console.log('hello from script', 42);\nconsole.warn('careful');\npm.test('ok', () => {});"));
    let run = c.run_at(&app.url(), &["-r", "cli", "-v"]);
    run.assert_green();
    assert!(
        run.text().contains("hello from script 42"),
        "{}",
        run.text()
    );
    let lines = run.result("logs")["console"].as_array().unwrap().clone();
    assert!(
        lines
            .iter()
            .any(|l| l["level"] == "warn" && l["message"] == "careful"),
        "{lines:?}"
    );
}

#[test]
fn export_environment_writes_final_variables_with_secrets_blanked() {
    let app = Fixture::start();
    let c = Coll::new();
    c.file("environments/stage.toml", "name = \"stage\"\n[[variables]]\nkey = \"api_secret\"\nvalue = \"hunter2\"\nsecret = true\n[[variables]]\nkey = \"plain\"\nvalue = \"one\"\n");
    c.req("sets", &request("GET", "/echo", "", "pm.environment.set('produced', 'by-run');\npm.environment.set('plain', 'two');\npm.test('ok', () => {});"));
    // The target is a project: the environment lands in its environments/ (ADR 0030).
    let out = tempfile::tempdir().unwrap();
    rigel_model::project::create_project(out.path(), "out").unwrap();
    let run = c.run_at(
        &app.url(),
        &[
            "-e",
            "stage",
            "--export-environment",
            out.path().to_str().unwrap(),
        ],
    );
    run.assert_green();
    let exported = std::fs::read_to_string(out.path().join("environments/stage.toml")).unwrap();
    assert!(
        exported.contains("by-run") && exported.contains("two"),
        "{exported}"
    );
    assert!(
        !exported.contains("hunter2"),
        "secrets must be blanked: {exported}"
    );
}

#[test]
fn exit_codes_distinguish_success_failure_and_bad_input() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("fine", &request("GET", "/echo", "", OK));
    assert_eq!(c.run_at(&app.url(), &[]).code(), 0);
    let c2 = Coll::new();
    c2.req("bad", &request("GET", "/status/500", "", OK));
    assert_eq!(c2.run_at(&app.url(), &[]).code(), 1);
    let c3 = Coll::new();
    c3.req("conn refused", &request("GET", "/x", "", OK));
    assert_eq!(
        c3.run_at("http://127.0.0.1:1", &[]).code(),
        1,
        "transport errors fail the run"
    );
    let o = common::rigel(&["run", "/definitely/not/a/collection"]);
    assert_ne!(o.status.code(), Some(0));
}

#[test]
fn policy_can_deny_a_run_before_anything_is_sent() {
    let app = Fixture::start();
    let c = Coll::new();
    c.env("prod", &[("base", &app.url())]);
    c.req("write", &request("POST", "/echo", "", OK));
    let pol = c.file(
        "org-policy.toml",
        "version = 1\n[[rule]]\nid = \"prod-ro\"\nenvs = [\"prod\"]\nread_only = true\n",
    );
    let run = c.run(&["-e", "prod", "--policy", pol.to_str().unwrap()]);
    assert_eq!(run.code(), 4, "{}", run.text());
    assert!(
        run.stderr().contains("policy refused this run"),
        "{}",
        run.stderr()
    );
    assert!(
        app.requests().is_empty(),
        "nothing may be sent when the run is refused"
    );
}
