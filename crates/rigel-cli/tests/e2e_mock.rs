//! Mock call verification and fault injection through the real `rigel` binary.
//!
//! `rigel run --mock <dir>` serves the saved examples of `<dir>` on loopback for the run;
//! requests of the run hit it through `{{rigel_mock_base}}` and `pm.mock.*` asserts on
//! what it received. Every check has a passing and a failing variant. Local servers only.

mod common;

use common::{Coll, request};

/// A mock collection with `GET /orders` and `POST /orders` examples.
fn mock_dir() -> Coll {
    let m = Coll::new();
    m.req(
        "List",
        "method = \"GET\"\nurl = \"{{base}}/orders\"\n[[examples]]\nname = \"ok\"\nstatus = 200\nbody = '[1,2]'\ncontent_type = \"application/json\"\n",
    );
    m.req(
        "Create",
        "method = \"POST\"\nurl = \"{{base}}/orders\"\n[[examples]]\nname = \"created\"\nstatus = 201\nbody = '{\"id\":7}'\ncontent_type = \"application/json\"\n",
    );
    m
}

/// A request to the mock (`{{rigel_mock_base}}` + `path`).
fn call(method: &str, path: &str, extra: &str, tests: &str) -> String {
    request(method, path, extra, tests).replace("{{base}}", "{{rigel_mock_base}}")
}

/// Everything a run reported: console text plus the failure messages of its tests.
fn msgs(r: &common::Run) -> String {
    let errs: Vec<String> = r
        .results()
        .iter()
        .flat_map(|x| x["tests"].as_array().cloned().unwrap_or_default())
        .filter_map(|t| t["error"].as_str().map(str::to_owned))
        .collect();
    format!("{}\n{}", r.text(), errs.join("\n"))
}

fn verify(js: &str) -> String {
    format!("pm.test('check', async () => {{ {js} }});")
}

/// Collection that calls the mock `n` times with GET /orders and once with POST, then verifies.
fn scenario(js: &str, gets: usize) -> Coll {
    let c = Coll::new();
    for i in 0..gets {
        c.req(
            &format!("get{i}"),
            &call(
                "GET",
                "/orders?page=1",
                "",
                "pm.test('ok', () => pm.response.to.have.status(200));",
            ),
        );
    }
    c.req(
        "post",
        &call(
            "POST",
            "/orders",
            "[body]\ntype = \"raw\"\ntext = 'sku-42'\n",
            "pm.test('created', () => pm.response.to.have.status(201));",
        ),
    );
    // A different path, so the verifying request itself is not counted as an /orders call.
    c.req("verify", &call("GET", "/probe", "", &verify(js)));
    c
}

fn run(c: &Coll, m: &Coll, extra: &[&str]) -> common::Run {
    let dir = m.path().to_string_lossy().into_owned();
    let mut args = vec!["--mock", dir.as_str()];
    args.extend_from_slice(extra);
    c.run(&args)
}

#[test]
fn verify_times_passes() {
    let m = mock_dir();
    let c = scenario(
        "await pm.mock.verify({ method: 'GET', path: '/orders', times: 2 });",
        2,
    );
    let r = run(&c, &m, &[]);
    r.assert_green();
    assert_eq!(r.code(), 0);
}

#[test]
fn verify_times_fails_correctly() {
    let m = mock_dir();
    let c = scenario(
        "await pm.mock.verify({ method: 'GET', path: '/orders', times: 5 });",
        2,
    );
    let r = run(&c, &m, &[]);
    assert_eq!(r.code(), 1, "{}", r.text());
    r.assert_failed("check");
    let err = msgs(&r);
    assert!(err.contains("exactly 5 time(s)"), "{err}");
    assert!(err.contains("called 2 time(s)"), "{err}");
}

#[test]
fn verify_with_query_and_body_passes() {
    let m = mock_dir();
    let c = scenario(
        "await pm.mock.verify({ method: 'GET', path: '/orders', query: { page: '1' }, times: 2 });
         await pm.mock.verify({ method: 'POST', path: '/orders', bodyContains: 'sku-42', times: 1 });",
        2,
    );
    run(&c, &m, &[]).assert_green();
}

#[test]
fn verify_with_wrong_body_fails_correctly() {
    let m = mock_dir();
    let c = scenario(
        "await pm.mock.verify({ method: 'POST', path: '/orders', bodyContains: 'sku-99' });",
        1,
    );
    let r = run(&c, &m, &[]);
    assert_eq!(r.code(), 1, "{}", r.text());
    assert!(msgs(&r).contains("body~"), "{}", msgs(&r));
}

#[test]
fn never_called_passes() {
    let m = mock_dir();
    let c = scenario(
        "await pm.mock.verify({ method: 'DELETE', path: '/orders', never: true });",
        1,
    );
    run(&c, &m, &[]).assert_green();
}

#[test]
fn never_called_fails_correctly() {
    let m = mock_dir();
    let c = scenario(
        "await pm.mock.verify({ method: 'POST', path: '/orders', never: true });",
        1,
    );
    let r = run(&c, &m, &[]);
    assert_eq!(r.code(), 1, "{}", r.text());
    assert!(msgs(&r).contains("never"), "{}", msgs(&r));
}

#[test]
fn called_in_order_passes() {
    let m = mock_dir();
    let c = scenario(
        "await pm.mock.verifyInOrder([{ method: 'GET', path: '/orders' }, { method: 'POST', path: '/orders' }]);",
        1,
    );
    run(&c, &m, &[]).assert_green();
}

#[test]
fn called_in_order_fails_correctly() {
    let m = mock_dir();
    // The scenario does GET then POST; POST then GET-with-page-1 did not happen after the POST.
    let c = scenario(
        "await pm.mock.verifyInOrder([{ method: 'POST', path: '/orders' }, { method: 'GET', path: '/orders', query: { page: '1' } }]);",
        1,
    );
    let r = run(&c, &m, &[]);
    assert_eq!(r.code(), 1, "{}", r.text());
    assert!(msgs(&r).contains("in that order"), "{}", msgs(&r));
}

#[test]
fn calls_returns_what_the_mock_received() {
    let m = mock_dir();
    let c = scenario(
        "const calls = await pm.mock.calls({ method: 'POST' });
         pm.expect(calls.length).to.equal(1);
         pm.expect(calls[0].body).to.equal('sku-42');
         pm.expect(calls[0].status).to.equal(201);",
        1,
    );
    run(&c, &m, &[]).assert_green();
}

#[test]
fn pm_mock_needs_the_flag() {
    let c = Coll::new();
    c.req(
        "v",
        &request(
            "GET",
            "/status/200",
            "",
            &verify("await pm.mock.verify({ path: '/x' });"),
        ),
    );
    let app = rigel_testkit::fixture::Fixture::start();
    let r = c.run_at(&app.url(), &[]);
    assert_eq!(r.code(), 1, "{}", r.text());
    assert!(msgs(&r).contains("pm.mock is not enabled"), "{}", msgs(&r));
}

// --------------------------------------------------------------- fault injection

fn faulty(rule: &str, js: &str, extra_req: &str) -> (Coll, Coll, String) {
    let m = mock_dir();
    let c = Coll::new();
    c.req("get", &call("GET", "/orders", extra_req, js));
    (c, m, rule.to_owned())
}

fn run_fault(c: &Coll, m: &Coll, rule: &str) -> common::Run {
    run(c, m, &["--mock-fault", rule])
}

#[test]
fn fault_status_passes() {
    let (c, m, rule) = faulty(
        "GET /orders=status:503",
        "pm.test('check', () => pm.response.to.have.status(503));",
        "",
    );
    run_fault(&c, &m, &rule).assert_green();
}

#[test]
fn fault_status_fails_correctly() {
    // The check expects the healthy 200, but the injected 503 arrives.
    let (c, m, rule) = faulty(
        "GET /orders=status:503",
        "pm.test('check', () => pm.response.to.have.status(200));",
        "",
    );
    let r = run_fault(&c, &m, &rule);
    assert_eq!(r.code(), 1, "{}", r.text());
    assert!(msgs(&r).contains("503"), "{}", msgs(&r));
}

#[test]
fn fault_status_first_n_then_recovers() {
    let m = mock_dir();
    let c = Coll::new();
    c.req(
        "a",
        &call(
            "GET",
            "/orders",
            "",
            "pm.test('first', () => pm.response.to.have.status(500));",
        ),
    );
    c.req(
        "b",
        &call(
            "GET",
            "/orders",
            "",
            "pm.test('second', () => pm.response.to.have.status(200));",
        ),
    );
    run_fault(&c, &m, "GET /orders=status:500@1").assert_green();
}

#[test]
fn fault_latency_passes() {
    let (c, m, rule) = faulty(
        "/orders=latency:400",
        "pm.test('check', () => pm.expect(pm.response.responseTime).to.be.at.least(350));",
        "",
    );
    run_fault(&c, &m, &rule).assert_green();
}

#[test]
fn fault_latency_fails_correctly() {
    let (c, m, rule) = faulty(
        "/orders=latency:400",
        "pm.test('check', () => pm.expect(pm.response.responseTime).to.be.below(100));",
        "",
    );
    let r = run_fault(&c, &m, &rule);
    assert_eq!(r.code(), 1, "{}", r.text());
    r.assert_failed("check");
}

#[test]
fn fault_garbage_passes() {
    let (c, m, rule) = faulty(
        "/orders=garbage",
        "pm.test('check', () => { let bad = false; try { pm.response.json(); } catch (e) { bad = true; } pm.expect(bad).to.equal(true); });",
        "",
    );
    run_fault(&c, &m, &rule).assert_green();
}

#[test]
fn fault_garbage_fails_correctly() {
    let (c, m, rule) = faulty(
        "/orders=garbage",
        "pm.test('check', () => pm.expect(pm.response.json()).to.eql([1, 2]));",
        "",
    );
    let r = run_fault(&c, &m, &rule);
    assert_eq!(r.code(), 1, "{}", r.text());
}

#[test]
fn fault_slow_body_still_delivers_the_body() {
    let (c, m, rule) = faulty(
        "/orders=slow:100",
        "pm.test('check', () => { pm.expect(pm.response.json()).to.eql([1, 2]); pm.expect(pm.response.responseTime).to.be.at.least(100); });",
        "",
    );
    run_fault(&c, &m, &rule).assert_green();
}

#[test]
fn fault_dropped_connection_is_reported_as_an_error() {
    let m = mock_dir();
    let c = Coll::new();
    c.req(
        "get",
        &call("GET", "/orders", "", "pm.test('never runs', () => true);"),
    );
    let r = run_fault(&c, &m, "/orders=drop");
    assert_eq!(
        r.code(),
        1,
        "a dropped connection must fail the run:\n{}",
        r.text()
    );
}

#[test]
fn fault_script_api_injects_and_clears() {
    let m = mock_dir();
    let c = Coll::new();
    c.req(
        "inject",
        &call(
            "GET",
            "/orders",
            "",
            "pm.test('check', async () => { await pm.mock.fault({ kind: 'status', status: 502, path: '/orders' }); });",
        ),
    );
    c.req(
        "faulted",
        &call(
            "GET",
            "/orders",
            "",
            "pm.test('bad gateway', () => pm.response.to.have.status(502));",
        ),
    );
    c.req(
        "cleared",
        &call(
            "GET",
            "/orders",
            "",
            "pm.test('check', async () => { await pm.mock.clearFaults(); });",
        ),
    );
    c.req(
        "healthy",
        &call(
            "GET",
            "/orders",
            "",
            "pm.test('ok again', () => pm.response.to.have.status(200));",
        ),
    );
    run(&c, &m, &[]).assert_green();
}

#[test]
fn bad_fault_rule_is_rejected() {
    let m = mock_dir();
    let c = Coll::new();
    c.req(
        "a",
        &call("GET", "/orders", "", "pm.test('x', () => true);"),
    );
    let r = run_fault(&c, &m, "/orders=explode");
    assert_ne!(r.code(), 0);
}
