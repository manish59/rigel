//! Scripting end to end: JS pre-request and test scripts, Python scripts, Chai
//! assertions, variable scopes and chaining, setup/teardown hooks, cookies via
//! `pm`, sandboxing (trust) and script failures.

mod common;

use common::{Coll, request};
use rigel_testkit::fixture::Fixture;

#[test]
fn pre_request_scripts_shape_the_request_that_is_sent() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "pre request",
        &request(
            "POST",
            "/echo?static=1",
            "[body]\ntype = \"json\"\ntext = '{\"id\": \"{{generated}}\"}'\n\
             [scripts.pre_request]\ncode = '''\n\
             pm.variables.set('generated', 'id-' + (6 * 7));\n\
             pm.request.headers.add({key: 'X-Added', value: 'by-script'});\n\
             pm.request.headers.upsert({key: 'X-Upsert', value: 'v2'});\n\
             console.log('pre-request ran');\n'''\n",
            "const r = pm.response.json();\n\
             pm.test('variable set in the script is used in the body', () => pm.expect(r.json.id).to.equal('id-42'));\n\
             pm.test('header added by the script', () => pm.expect(r.headers['x-added']).to.equal('by-script'));\n\
             pm.test('upsert', () => pm.expect(r.headers['x-upsert']).to.equal('v2'));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    assert_eq!(app.last().header("x-added"), Some("by-script"));
}

#[test]
fn variables_flow_between_requests_through_the_environment_and_the_alias_scopes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.env("run", &[("seed", "from-env")]);
    c.req(
        "producer",
        &request(
            "GET",
            "/json",
            "",
            "const j = pm.response.json();\n\
             pm.environment.set('first_item', String(j.items[0]));\n\
             pm.collectionVariables.set('nested_a', j.nested.a);\n\
             pm.globals.set('shared', 'g-' + j.items.length);\n\
             pm.test('produced', () => pm.expect(j.ok).to.equal(true));",
        ),
    );
    c.req(
        "consumer",
        &request(
            "GET",
            "/echo?first={{first_item}}&nested={{nested_a}}&g={{shared}}&seed={{seed}}",
            "",
            "const q = pm.response.json().query_params;\n\
             pm.test('environment var set by previous request', () => pm.expect(q.first).to.eql(['1']));\n\
             pm.test('collection var', () => pm.expect(q.nested).to.eql(['b']));\n\
             pm.test('global var', () => pm.expect(q.g).to.eql(['g-3']));\n\
             pm.test('initial env var still there', () => pm.expect(q.seed).to.eql(['from-env']));\n\
             pm.test('pm.info', () => { pm.expect(pm.info.requestName).to.equal('consumer'); });",
        ),
    );
    c.run_at(&app.url(), &["-e", "run"]).assert_green();
}

#[test]
fn chai_assertion_styles_all_work_and_failures_carry_a_message() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "chai",
        &request(
            "GET",
            "/json",
            "",
            r#"const j = pm.response.json();
pm.test('equal / eql / deep', () => { pm.expect(j.ok).to.equal(true); pm.expect(j.items).to.eql([1, 2, 3]); pm.expect(j.nested).to.deep.equal({a: 'b'}); });
pm.test('property / keys', () => { pm.expect(j).to.have.property('items'); pm.expect(j).to.have.all.keys('ok', 'items', 'nested'); pm.expect(j.nested).to.have.property('a', 'b'); });
pm.test('length / include / members', () => { pm.expect(j.items).to.have.lengthOf(3); pm.expect(j.items).to.include(2); pm.expect(j.items).to.have.members([3, 2, 1]); });
pm.test('type checks', () => { pm.expect(j.ok).to.be.a('boolean'); pm.expect(j.items).to.be.an('array'); pm.expect(j.nested).to.be.an('object'); pm.expect(null).to.be.null; pm.expect(undefined).to.be.undefined; });
pm.test('numeric', () => { pm.expect(5).to.be.above(3); pm.expect(5).to.be.at.most(5); pm.expect(5).to.be.within(1, 10); pm.expect(0.3).to.be.closeTo(0.30000001, 0.001); });
pm.test('string', () => { pm.expect('hello world').to.match(/wor/); pm.expect('hello').to.have.string('ell'); pm.expect('x').to.be.oneOf(['x', 'y']); });
pm.test('negation and ok', () => { pm.expect(1).to.not.equal(2); pm.expect('a').to.be.ok; pm.expect('').to.not.be.ok; });
pm.test('throws', () => { pm.expect(() => { throw new TypeError('bad'); }).to.throw(TypeError, 'bad'); });
pm.test('response helpers', () => { pm.response.to.have.status(200); pm.response.to.be.ok; pm.response.to.be.json; pm.response.to.have.header('content-type'); pm.expect(pm.response.responseTime).to.be.a('number'); });
pm.test('intentionally failing equality', () => { pm.expect(j.items).to.eql([9, 9]); });
"#,
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    run.assert_failed("intentionally failing equality");
    let all = run.tests();
    assert_eq!(all.len(), 10);
    assert_eq!(
        all.iter().filter(|(_, ok)| *ok).count(),
        9,
        "only the deliberate failure fails: {all:?}"
    );
    // The failure message is in the report.
    let report = serde_json::to_string(&run.report).unwrap();
    assert!(
        report.contains("expected") && report.contains("[ 9, 9 ]")
            || report.contains("9,9")
            || report.contains("9, 9"),
        "{report}"
    );
}

#[test]
fn python_scripts_run_pre_request_and_tests() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "python",
        &request(
            "POST",
            "/echo",
            "[body]\ntype = \"json\"\ntext = '{\"v\": \"{{py_var}}\"}'\n\
             [scripts.pre_request]\nlang = \"python\"\ncode = '''\npm.variables.set(\"py_var\", \"from-python\")\n'''\n",
            "",
        )
        .replace(
            "[scripts.tests]\ncode = '''\n\n'''\n",
            "[scripts.tests]\nlang = \"python\"\ncode = '''\n@pm.test(\"python sees the response\")\ndef _():\n    j = pm.response.json()\n    assert pm.response.status == 200\n    pm.expect(j[\"json\"][\"v\"]).to.equal(\"from-python\")\n    pm.expect(j[\"method\"]).to.equal(\"POST\")\n\npm.test(\"python one-liner\", lambda: pm.expect([1, 2, 3]).to.have.length_of(3))\n'''\n",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    assert!(app.last().text().contains("from-python"));
}

#[test]
fn python_failures_name_the_failed_test() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "py fail",
        &request("GET", "/echo", "", "").replace(
            "[scripts.tests]\ncode = '''\n\n'''\n",
            "[scripts.tests]\nlang = \"python\"\ncode = '''\npm.test(\"py passes\", lambda: pm.expect(1).to.equal(1))\npm.test(\"py fails\", lambda: pm.expect(1).to.equal(2))\n'''\n",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    run.assert_failed("py fails");
    assert!(run.tests().iter().any(|(n, ok)| n == "py passes" && *ok));
}

#[test]
fn collection_setup_and_teardown_hooks_run_around_the_requests() {
    let app = Fixture::start();
    let c = Coll::with_meta(
        "\n[scripts.setup]\ncode = '''\npm.sendRequest({url: pm.environment.get('base') + '/echo?hook=setup', method: 'GET'});\n'''\n\
         [scripts.teardown]\ncode = '''\npm.sendRequest({url: pm.environment.get('base') + '/echo?hook=teardown', method: 'GET'});\n'''\n",
    );
    c.req(
        "one",
        &request(
            "GET",
            "/echo?n=1",
            "",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    c.req(
        "two",
        &request(
            "GET",
            "/echo?n=2",
            "",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let order: Vec<String> = app.requests().iter().map(|r| r.query.clone()).collect();
    assert_eq!(order, ["hook=setup", "n=1", "n=2", "hook=teardown"]);
}

#[test]
fn teardown_still_runs_after_a_failure_with_bail() {
    let app = Fixture::start();
    let c = Coll::with_meta(
        "\n[scripts.teardown]\ncode = '''\npm.sendRequest({url: pm.environment.get('base') + '/echo?hook=teardown', method: 'GET'});\n'''\n",
    );
    c.req(
        "fails",
        &request(
            "GET",
            "/status/500",
            "",
            "pm.test('boom', () => pm.response.to.have.status(200));",
        ),
    );
    c.req(
        "skipped",
        &request(
            "GET",
            "/echo?skipped=1",
            "",
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &["--bail"]);
    assert_eq!(run.code(), 1);
    let q: Vec<String> = app.requests().iter().map(|r| r.query.clone()).collect();
    assert!(
        !q.contains(&"skipped=1".to_string()),
        "--bail stops at the first failure: {q:?}"
    );
    assert!(
        q.contains(&"hook=teardown".to_string()),
        "teardown runs even after a failure: {q:?}"
    );
}

#[test]
fn a_script_that_throws_fails_that_request_without_stopping_the_run() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "throws",
        &request(
            "GET",
            "/echo",
            "[scripts.pre_request]\ncode = 'throw new Error(\"kaboom\");'\n",
            "pm.test('unreachable', () => {});",
        ),
    );
    c.req(
        "after",
        &request(
            "GET",
            "/echo?after=1",
            "",
            "pm.test('ran after the failure', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(run.code(), 1, "{}", run.text());
    assert!(
        serde_json::to_string(&run.report)
            .unwrap()
            .contains("kaboom")
    );
    assert!(
        app.requests().iter().any(|r| r.query == "after=1"),
        "the next request still ran"
    );
}

#[test]
fn pm_cookies_and_the_jar_are_visible_to_scripts() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("set", &request("GET", "/cookies/set?token=abc", "", "pm.test('cookie readable in script', () => pm.expect(pm.cookies.get('token')).to.equal('abc'));"));
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn restricted_trust_skips_scripts_and_marks_the_run_incomplete() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "scripted",
        &request(
            "GET",
            "/echo",
            "",
            "pm.test('would pass', () => pm.response.to.have.status(200));",
        ),
    );
    let store = c.path().join("none-trusted.toml");
    // No --trust: rigel run directly.
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args([
            "run",
            c.path().to_str().unwrap(),
            "--no-interactive",
            "--json",
            "--env-var",
            &format!("base={}", app.url()),
        ])
        .env("RIGEL_TRUST_FILE", &store)
        .env_remove("RIGEL_TRUST")
        .output()
        .unwrap();
    let v = common::json_of(&o);
    assert_eq!(v["data"]["trust"], "restricted");
    assert_eq!(v["data"]["incomplete"], true);
    assert_eq!(v["data"]["stats"]["tests_passed"], 0, "no script ran");
    assert_eq!(app.requests().len(), 1, "the request itself is still sent");
    assert_eq!(
        o.status.code(),
        Some(1),
        "a run that skipped its tests is not a pass"
    );
}

#[test]
fn script_timeout_aborts_an_infinite_loop() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "spin",
        &request(
            "GET",
            "/echo",
            "[scripts.pre_request]\ncode = 'while (true) {}'\n",
            "pm.test('x', () => {});",
        ),
    );
    let run = c.run_at(&app.url(), &["--timeout-script", "300"]);
    assert_eq!(run.code(), 1, "{}", run.text());
}

#[test]
fn sandbox_blocks_filesystem_and_process_access() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "sandbox",
        &request(
            "GET",
            "/echo",
            "",
            "pm.test('no require(fs)', () => { let blocked = false; try { const fs = require('fs'); fs.readFileSync('/etc/passwd'); } catch (e) { blocked = true; } pm.expect(blocked).to.equal(true); });\n\
             pm.test('no process', () => pm.expect(typeof process).to.equal('undefined'));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
}
