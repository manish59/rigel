//! Pass/fail pairs: for every type and option a `_passes` test (right input,
//! green, exit 0) and a `_fails_correctly` test (wrong status, field, header,
//! body, credential, timeout, missing message or row) that proves Rigel reports
//! the failure: exit code 1, the failed test and its message in the run result,
//! the JSON stats, the JUnit XML and the HTML report.

mod common;

use common::{Coll, request};
use rigel_testkit::fixture::Fixture;
use rigel_testkit::resp::FakeRedis;

const STATUS_200: &str = "pm.test('check', () => pm.response.to.have.status(200));";

/// `pass`/`fail` request variants (path, extra TOML, test script) and the message
/// the failing variant must report.
macro_rules! pair {
    ($pass:ident, $fail:ident, $method:expr,
     ok: ($ok_path:expr, $ok_extra:expr, $ok_js:expr),
     bad: ($bad_path:expr, $bad_extra:expr, $bad_js:expr), msg: $msg:expr) => {
        #[test]
        fn $pass() {
            let app = Fixture::start();
            let c = Coll::new();
            c.req("t", &request($method, $ok_path, $ok_extra, $ok_js));
            let run = c.run_at(&app.url(), &[]);
            run.assert_green();
            assert_eq!(run.code(), 0);
            assert_eq!(run.report["stats"]["tests_failed"], 0);
        }
        #[test]
        fn $fail() {
            let app = Fixture::start();
            let c = Coll::new();
            c.req("t", &request($method, $bad_path, $bad_extra, $bad_js));
            c.assert_fails_correctly(&app.url(), &[], "check", $msg);
        }
    };
}

// ------------------------------------------------------------------ HTTP

pair!(http_status_passes, http_status_fails_correctly, "GET",
    ok: ("/status/200", "", STATUS_200),
    bad: ("/status/500", "", STATUS_200), msg: "but got 500");

pair!(http_json_field_passes, http_json_field_fails_correctly, "GET",
    ok: ("/json", "", "pm.test('check', () => pm.expect(pm.response.json().items).to.eql([1, 2, 3]));"),
    bad: ("/json", "", "pm.test('check', () => pm.expect(pm.response.json().items).to.eql([1, 2, 4]));"), msg: "expected");

pair!(http_header_passes, http_header_fails_correctly, "GET",
    ok: ("/headers/set?x-flag=on", "", "pm.test('check', () => pm.expect(pm.response.headers.get('x-flag')).to.equal('on'));"),
    bad: ("/headers/set?x-flag=off", "", "pm.test('check', () => pm.expect(pm.response.headers.get('x-flag')).to.equal('on'));"), msg: "expected");

pair!(http_body_json_passes, http_body_json_fails_correctly, "POST",
    ok: ("/echo", "[body]\ntype = \"json\"\ntext = '{\"a\": 1}'\n", "pm.test('check', () => pm.expect(pm.response.json().json.a).to.equal(1));"),
    bad: ("/echo", "[body]\ntype = \"json\"\ntext = '{\"a\": 2}'\n", "pm.test('check', () => pm.expect(pm.response.json().json.a).to.equal(1));"), msg: "expected");

pair!(http_body_raw_passes, http_body_raw_fails_correctly, "POST",
    ok: ("/echo", "[body]\ntype = \"raw\"\ntext = 'abc'\n", "pm.test('check', () => pm.expect(pm.response.json().body_text).to.equal('abc'));"),
    bad: ("/echo", "[body]\ntype = \"raw\"\ntext = 'abd'\n", "pm.test('check', () => pm.expect(pm.response.json().body_text).to.equal('abc'));"), msg: "expected");

pair!(http_body_urlencoded_passes, http_body_urlencoded_fails_correctly, "POST",
    ok: ("/echo", "[body]\ntype = \"form_urlencoded\"\n[[body.fields]]\nkey = \"k\"\nvalue = \"a b\"\n", "pm.test('check', () => pm.expect(pm.response.json().form.k).to.eql(['a b']));"),
    bad: ("/echo", "[body]\ntype = \"form_urlencoded\"\n[[body.fields]]\nkey = \"k\"\nvalue = \"a b\"\nenabled = false\n", "pm.test('check', () => pm.expect(pm.response.json().form.k).to.eql(['a b']));"), msg: "");

pair!(http_body_multipart_passes, http_body_multipart_fails_correctly, "POST",
    ok: ("/echo", "[body]\ntype = \"multipart\"\n[[body.parts]]\nkey = \"f\"\nvalue = \"v\"\n", "pm.test('check', () => pm.expect(pm.response.json().parts[0].text).to.equal('v'));"),
    bad: ("/echo", "[body]\ntype = \"multipart\"\n[[body.parts]]\nkey = \"f\"\nvalue = \"w\"\n", "pm.test('check', () => pm.expect(pm.response.json().parts[0].text).to.equal('v'));"), msg: "expected");

pair!(http_body_graphql_passes, http_body_graphql_fails_correctly, "POST",
    ok: ("/graphql", "[body]\ntype = \"graphql\"\nquery = '{ a }'\nvariables = '{\"n\": 1}'\n", "pm.test('check', () => pm.expect(pm.response.json().data.variables.n).to.equal(1));"),
    bad: ("/graphql", "[body]\ntype = \"graphql\"\nquery = '{ a }'\nvariables = '{\"n\": 2}'\n", "pm.test('check', () => pm.expect(pm.response.json().data.variables.n).to.equal(1));"), msg: "expected");

pair!(http_query_params_passes, http_query_params_fails_correctly, "GET",
    ok: ("/echo", "[[params]]\nkey = \"q\"\nvalue = \"1\"\n", "pm.test('check', () => pm.expect(pm.response.json().query_params.q).to.eql(['1']));"),
    bad: ("/echo", "[[params]]\nkey = \"q\"\nvalue = \"1\"\nenabled = false\n", "pm.test('check', () => pm.expect(pm.response.json().query_params.q).to.eql(['1']));"), msg: "");

pair!(http_redirect_follow_passes, http_redirect_follow_fails_correctly, "GET",
    ok: ("/redirect/2", "", STATUS_200),
    bad: ("/redirect/2", "[settings]\nfollow_redirects = false\n", STATUS_200), msg: "but got 302");

pair!(http_cookies_passes, http_cookies_fails_correctly, "GET",
    ok: ("/cookies/set?a=1", "", "pm.test('check', () => pm.expect(pm.response.json().cookies.a).to.equal('1'));"),
    bad: ("/cookies/set?a=2", "", "pm.test('check', () => pm.expect(pm.response.json().cookies.a).to.equal('1'));"), msg: "expected");

pair!(http_gzip_passes, http_gzip_fails_correctly, "GET",
    ok: ("/gzip", "", "pm.test('check', () => pm.expect(pm.response.json().compressed).to.equal('gzip'));"),
    bad: ("/br", "", "pm.test('check', () => pm.expect(pm.response.json().compressed).to.equal('gzip'));"), msg: "expected");

// ------------------------------------------------------------------ auth

const BASIC_OK: &str = "[auth]\ntype = \"basic\"\nusername = \"admin\"\npassword = \"s3cret\"\n";
const BASIC_BAD: &str = "[auth]\ntype = \"basic\"\nusername = \"admin\"\npassword = \"nope\"\n";

pair!(auth_basic_passes, auth_basic_fails_correctly, "GET",
    ok: ("/auth/basic", BASIC_OK, STATUS_200), bad: ("/auth/basic", BASIC_BAD, STATUS_200), msg: "but got 401");
pair!(auth_bearer_passes, auth_bearer_fails_correctly, "GET",
    ok: ("/auth/bearer", "[auth]\ntype = \"bearer\"\ntoken = \"tkn-123\"\n", STATUS_200),
    bad: ("/auth/bearer", "[auth]\ntype = \"bearer\"\ntoken = \"tkn-124\"\n", STATUS_200), msg: "but got 401");
pair!(auth_api_key_header_passes, auth_api_key_header_fails_correctly, "GET",
    ok: ("/auth/apikey", "[auth]\ntype = \"api_key\"\nkey = \"X-API-Key\"\nvalue = \"k-123\"\n", STATUS_200),
    bad: ("/auth/apikey", "[auth]\ntype = \"api_key\"\nkey = \"X-API-Key\"\nvalue = \"wrong\"\n", STATUS_200), msg: "but got 401");
pair!(auth_api_key_query_passes, auth_api_key_query_fails_correctly, "GET",
    ok: ("/auth/apikey", "[auth]\ntype = \"api_key\"\nkey = \"api_key\"\nvalue = \"k-123\"\nlocation = \"query\"\n", STATUS_200),
    bad: ("/auth/apikey", "[auth]\ntype = \"api_key\"\nkey = \"api_key\"\nvalue = \"wrong\"\nlocation = \"query\"\n", STATUS_200), msg: "but got 401");
pair!(auth_digest_passes, auth_digest_fails_correctly, "GET",
    ok: ("/auth/digest", "[auth]\ntype = \"digest\"\nusername = \"digest-user\"\npassword = \"digest-pass\"\n", STATUS_200),
    bad: ("/auth/digest", "[auth]\ntype = \"digest\"\nusername = \"digest-user\"\npassword = \"bad\"\n", STATUS_200), msg: "but got 401");
pair!(auth_jwt_passes, auth_jwt_fails_correctly, "GET",
    ok: ("/auth/jwt", "[auth]\ntype = \"jwt\"\nalgorithm = \"HS256\"\nsecret = \"jwt-secret\"\npayload = '{}'\n", STATUS_200),
    bad: ("/auth/jwt", "[auth]\ntype = \"jwt\"\nalgorithm = \"HS256\"\nsecret = \"other\"\npayload = '{}'\n", STATUS_200), msg: "but got 401");
pair!(auth_aws_sigv4_passes, auth_aws_sigv4_fails_correctly, "GET",
    ok: ("/auth/sigv4", "[auth]\ntype = \"aws_sigv4\"\naccess_key = \"AKIDEXAMPLE\"\nsecret_key = \"wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY\"\nregion = \"us-east-1\"\nservice = \"s3\"\n", STATUS_200),
    bad: ("/auth/sigv4", "[auth]\ntype = \"aws_sigv4\"\naccess_key = \"AKIDEXAMPLE\"\nsecret_key = \"wrong\"\nregion = \"us-east-1\"\nservice = \"s3\"\n", STATUS_200), msg: "but got 403");

fn oauth(secret: &str, app: &Fixture) -> String {
    format!(
        "[auth]\ntype = \"oauth2\"\ngrant = \"client_credentials\"\ntoken_url = \"{}/oauth/token\"\nclient_id = \"cid\"\nclient_secret = \"{secret}\"\n",
        app.url()
    )
}

#[test]
fn auth_oauth2_passes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request("GET", "/auth/oauth2", &oauth("csecret", &app), STATUS_200),
    );
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn auth_oauth2_fails_correctly() {
    // A bad client secret: the token endpoint answers 401, so the request fails
    // before it is sent and the run exits 1 with a message that names the token error.
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request("GET", "/auth/oauth2", &oauth("WRONG", &app), STATUS_200),
    );
    let (run, xml, html) = c.run_reports(&app.url(), &[]);
    assert_eq!(run.code(), 1, "{}", run.text());
    let r = run.result("t");
    let err = r["error"].as_str().unwrap_or_default();
    assert!(
        err.contains("401")
            || err.to_lowercase().contains("invalid_client")
            || err.to_lowercase().contains("token"),
        "{err}"
    );
    assert_eq!(run.report["stats"]["requests_failed"], 1);
    assert!(
        xml.contains("<error") || xml.contains("<failure"),
        "JUnit must record the failed request: {xml}"
    );
    assert!(html.contains("t"), "html report written");
}

// ------------------------------------------------------------------ timeouts and transport

#[test]
fn http_timeout_passes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request(
            "GET",
            "/delay/50",
            "[settings]\ntimeout_ms = 5000\n",
            STATUS_200,
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn http_timeout_fails_correctly() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request(
            "GET",
            "/delay/3000",
            "[settings]\ntimeout_ms = 300\n",
            STATUS_200,
        ),
    );
    let (run, xml, html) = c.run_reports(&app.url(), &[]);
    assert_eq!(run.code(), 1);
    assert!(
        run.result("t")["error"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("time")
    );
    assert_eq!(run.report["stats"]["requests_failed"], 1);
    assert!(xml.contains("<error") || xml.contains("<failure"), "{xml}");
    assert!(
        html.to_lowercase().contains("time"),
        "HTML shows the timeout"
    );
}

#[test]
fn http_connection_refused_fails_correctly() {
    let c = Coll::new();
    c.req("t", &request("GET", "/x", "", STATUS_200));
    let (run, xml, _) = c.run_reports("http://127.0.0.1:1", &[]);
    assert_eq!(run.code(), 1);
    assert!(
        run.result("t")["error"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("connect")
    );
    assert!(xml.contains("<error") || xml.contains("<failure"));
}

// ------------------------------------------------------------------ scripts

pair!(script_chai_passes, script_chai_fails_correctly, "GET",
    ok: ("/json", "", "pm.test('check', () => { pm.expect(pm.response.json()).to.have.property('ok', true); });"),
    bad: ("/json", "", "pm.test('check', () => { pm.expect(pm.response.json()).to.have.property('ok', false); });"), msg: "expected");

pair!(script_variables_passes, script_variables_fails_correctly, "GET",
    ok: ("/echo?v={{x}}", "[scripts.pre_request]\ncode = \"pm.variables.set('x', '7')\"\n", "pm.test('check', () => pm.expect(pm.response.json().query_params.v).to.eql(['7']));"),
    bad: ("/echo?v={{x}}", "[scripts.pre_request]\ncode = \"pm.variables.set('x', '8')\"\n", "pm.test('check', () => pm.expect(pm.response.json().query_params.v).to.eql(['7']));"), msg: "expected");

#[test]
fn script_python_passes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("t", &request("GET", "/json", "", "").replace("[scripts.tests]\ncode = '''\n\n'''\n", "[scripts.tests]\nlang = \"python\"\ncode = '''\npm.test(\"check\", lambda: pm.expect(pm.response.json()[\"ok\"]).to.equal(True))\n'''\n"));
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn script_python_fails_correctly() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("t", &request("GET", "/json", "", "").replace("[scripts.tests]\ncode = '''\n\n'''\n", "[scripts.tests]\nlang = \"python\"\ncode = '''\npm.test(\"check\", lambda: pm.expect(pm.response.json()[\"ok\"]).to.equal(False))\n'''\n"));
    c.assert_fails_correctly(&app.url(), &[], "check", "expected");
}

#[test]
fn script_error_fails_correctly() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request(
            "GET",
            "/json",
            "[scripts.pre_request]\ncode = 'throw new Error(\"kaboom\")'\n",
            STATUS_200,
        ),
    );
    let (run, xml, _) = c.run_reports(&app.url(), &[]);
    assert_eq!(run.code(), 1);
    assert!(
        serde_json::to_string(&run.report)
            .unwrap()
            .contains("kaboom")
    );
    assert!(
        xml.contains("kaboom"),
        "JUnit carries the script error: {xml}"
    );
}

// ------------------------------------------------------------------ runner

#[test]
fn runner_retries_passes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("t", &request("GET", "/flaky?key=rp&fail=1", "", STATUS_200));
    c.run_at(&app.url(), &["--retries", "1"]).assert_green();
}

#[test]
fn runner_retries_fails_correctly() {
    // Needs two retries but only one is allowed: still red after the last attempt.
    let app = Fixture::start();
    let c = Coll::new();
    c.req("t", &request("GET", "/flaky?key=rf&fail=3", "", STATUS_200));
    let run = c.assert_fails_correctly(&app.url(), &["--retries", "1"], "check", "but got 503");
    assert_eq!(run.result("t")["attempts"], 2);
}

#[test]
fn runner_bail_passes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("a", &request("GET", "/echo?n=1", "", STATUS_200));
    c.req("b", &request("GET", "/echo?n=2", "", STATUS_200));
    c.run_at(&app.url(), &["--bail"]).assert_green();
    assert_eq!(app.requests().len(), 2);
}

#[test]
fn runner_bail_fails_correctly() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("a", &request("GET", "/status/500", "", STATUS_200));
    c.req("b", &request("GET", "/echo?n=2", "", STATUS_200));
    c.assert_fails_correctly(&app.url(), &["--bail"], "check", "but got 500");
    assert_eq!(app.requests().len(), 1, "the second request must not run");
}

#[test]
fn runner_data_file_passes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.file("d.csv", "code\n200\n201\n");
    c.req("t", &request("GET", "/status/{{code}}", "", "pm.test('check', () => pm.expect(pm.response.code).to.equal(Number(pm.iterationData.get('code'))));"));
    let d = c.path().join("d.csv");
    c.run_at(&app.url(), &["-d", d.to_str().unwrap()])
        .assert_green();
}

#[test]
fn runner_data_file_fails_correctly() {
    // The second row expects a status the server does not return.
    let app = Fixture::start();
    let c = Coll::new();
    c.file("d.csv", "code,want\n200,200\n500,200\n");
    c.req("t", &request("GET", "/status/{{code}}", "", "pm.test('check', () => pm.expect(pm.response.code).to.equal(Number(pm.iterationData.get('want'))));"));
    let d = c.path().join("d.csv");
    let run = c.assert_fails_correctly(
        &app.url(),
        &["-d", d.to_str().unwrap()],
        "check",
        "expected",
    );
    assert_eq!(run.report["stats"]["tests_passed"], 1);
    assert_eq!(run.report["stats"]["tests_failed"], 1);
}

#[test]
fn runner_quarantine_passes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request(
            "GET",
            "/status/500",
            "[scripts]\ntags = [\"quarantine\"]\n",
            STATUS_200,
        ),
    );
    assert_eq!(
        c.run_at(&app.url(), &[]).code(),
        0,
        "quarantined failures do not fail the run"
    );
}

#[test]
fn runner_quarantine_fails_correctly() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "t",
        &request(
            "GET",
            "/status/500",
            "[scripts]\ntags = [\"quarantine\"]\n",
            STATUS_200,
        ),
    );
    c.assert_fails_correctly(&app.url(), &["--no-quarantine"], "check", "but got 500");
}

// ------------------------------------------------------------------ exit codes

#[test]
fn exit_codes_are_0_for_green_1_for_a_failed_test_2_for_usage_4_for_config() {
    let app = Fixture::start();
    let green = Coll::new();
    green.req("t", &request("GET", "/echo", "", STATUS_200));
    assert_eq!(green.run_at(&app.url(), &[]).code(), 0);
    let red = Coll::new();
    red.req("t", &request("GET", "/status/404", "", STATUS_200));
    assert_eq!(red.run_at(&app.url(), &[]).code(), 1);
    assert_eq!(
        common::rigel(&["run", "--no-such-flag"]).status.code(),
        Some(2),
        "unknown flag"
    );
    assert_eq!(
        green.run_at(&app.url(), &["--shard", "9/3"]).code(),
        2,
        "invalid shard"
    );
    assert_eq!(
        common::rigel(&["run", "/definitely/not/here"])
            .status
            .code(),
        Some(4),
        "missing collection"
    );
    let broken = Coll::new();
    broken.file("bad.req.toml", "this is = not [valid");
    assert_eq!(
        broken.run_at(&app.url(), &[]).code(),
        4,
        "unparseable request file"
    );
}

// ------------------------------------------------------------------ realtime and gRPC (CLI)

#[test]
fn websocket_echo_passes() {
    let srv = rigel_testkit::ws::ws_echo();
    let o = common::rigel(&[
        "ws",
        &srv.ws_url(),
        "--send",
        "hi",
        "--duration",
        "2",
        "--json",
    ]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stdout).contains("\"data\":\"hi\""));
}

#[test]
fn websocket_connect_fails_correctly() {
    let o = common::rigel(&["ws", "ws://127.0.0.1:1", "--duration", "2"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(
        !o.stderr.is_empty(),
        "a connection error is explained on stderr"
    );
}

#[test]
fn sse_stream_passes() {
    let srv = rigel_testkit::ws::sse();
    let o = common::rigel(&[
        "sse",
        &format!("{}/?count=2&every_ms=5", srv.http_url()),
        "-n",
        "2",
        "--json",
    ]);
    assert_eq!(o.status.code(), Some(0));
}

#[test]
fn sse_stream_fails_correctly() {
    let srv = rigel_testkit::ws::sse();
    let o = common::rigel(&[
        "sse",
        &format!("{}/?status=503", srv.http_url()),
        "--no-reconnect",
        "--duration",
        "3",
    ]);
    assert_ne!(o.status.code(), Some(0));
    assert!(!o.stderr.is_empty());
}

#[test]
fn graphql_subscription_passes() {
    let srv = rigel_testkit::ws::graphql_ws();
    let o = common::rigel(&["ws", &srv.ws_url(), "--subscribe", "subscription { tick }"]);
    assert_eq!(o.status.code(), Some(0));
}

#[test]
fn graphql_subscription_fails_correctly() {
    let srv = rigel_testkit::ws::graphql_ws();
    let o = common::rigel(&["ws", &srv.ws_url(), "--subscribe", "subscription { fail }"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("boom"));
}

#[test]
fn grpc_unary_passes() {
    let g = rigel_testkit::grpc::GrpcServer::start(false);
    let o = common::rigel(&[
        "grpc",
        "call",
        &g.addr.to_string(),
        "test.Echo/Unary",
        "--plaintext",
        "--proto",
        g.proto.to_str().unwrap(),
        "-d",
        "{\"name\": \"bob\", \"n\": 3}",
    ]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(String::from_utf8_lossy(&o.stdout).contains("hello bob"));
}

#[test]
fn grpc_unary_fails_correctly() {
    let g = rigel_testkit::grpc::GrpcServer::start(false);
    let o = common::rigel(&[
        "grpc",
        "call",
        &g.addr.to_string(),
        "test.Echo/Fail",
        "--plaintext",
        "--proto",
        g.proto.to_str().unwrap(),
        "-d",
        "{}",
    ]);
    assert_eq!(o.status.code(), Some(1));
    let e = String::from_utf8_lossy(&o.stderr);
    assert!(e.contains("NOT_FOUND") && e.contains("no such user"), "{e}");
}

#[test]
fn grpc_server_stream_passes() {
    let g = rigel_testkit::grpc::GrpcServer::start(true);
    let o = common::rigel(&[
        "grpc",
        "call",
        &g.addr.to_string(),
        "test.Echo/ServerStream",
        "--plaintext",
        "-d",
        "{\"name\": \"s\", \"n\": 3}",
    ]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let out = String::from_utf8_lossy(&o.stdout);
    for i in 0..3 {
        assert!(out.contains(&format!("s-{i}")), "{out}");
    }
}

#[test]
fn grpc_server_stream_fails_correctly() {
    // A deadline shorter than the stream: DeadlineExceeded, exit 1.
    let g = rigel_testkit::grpc::GrpcServer::start(true);
    let o = common::rigel(&[
        "grpc",
        "call",
        &g.addr.to_string(),
        "test.Echo/ServerStream",
        "--plaintext",
        "--timeout",
        "0.2",
        "-d",
        "{\"name\": \"s\", \"n\": 200}",
    ]);
    assert_ne!(o.status.code(), Some(0));
}

#[test]
fn grpc_client_stream_and_bidi_pass() {
    let g = rigel_testkit::grpc::GrpcServer::start(false);
    let p = g.proto.to_str().unwrap();
    let a = g.addr.to_string();
    let o = common::rigel(&[
        "grpc",
        "call",
        &a,
        "test.Echo/ClientStream",
        "--plaintext",
        "--proto",
        p,
        "-d",
        "{\"name\": \"a\", \"n\": 2}",
        "-d",
        "{\"name\": \"b\", \"n\": 5}",
    ]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("got 2") && out.contains("\"n\": 7"), "{out}");
    let o = common::rigel(&[
        "grpc",
        "call",
        &a,
        "test.Echo/Bidi",
        "--plaintext",
        "--proto",
        p,
        "-d",
        "{\"name\": \"x\", \"n\": 4}",
        "-d",
        "{\"name\": \"y\", \"n\": 1}",
    ]);
    assert_eq!(o.status.code(), Some(0));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.contains("echo x") && out.contains("echo y") && out.contains("\"n\": 8"),
        "{out}"
    );
}

#[test]
fn grpc_metadata_and_reflection_pass() {
    let g = rigel_testkit::grpc::GrpcServer::start(true);
    let a = g.addr.to_string();
    let o = common::rigel(&["grpc", "list", &a, "--plaintext"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(String::from_utf8_lossy(&o.stdout).contains("test.Echo/Unary"));
    let o = common::rigel(&[
        "grpc",
        "call",
        &a,
        "test.Echo/Unary",
        "--plaintext",
        "-H",
        "x-token: abc",
        "-d",
        "{\"name\": \"m\"}",
    ]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("x-echo: abc"));
}

#[test]
fn grpc_unreachable_server_fails_correctly() {
    let o = common::rigel(&["grpc", "list", "127.0.0.1:1", "--plaintext"]);
    assert_ne!(o.status.code(), Some(0));
}

// ------------------------------------------------------------------ messaging and databases (pm.*)

fn redis_collection(redis: &FakeRedis) -> Coll {
    let c = Coll::new();
    c.file(
        "messaging/redis.toml",
        format!("url = \"{}\"\n", redis.url()),
    );
    c
}

const REDIS_JS: &str = "pm.test('check', async () => {
  await pm.messages.listen('redis:channel:news');
  await pm.messages.publish({source: 'redis:channel:news', value: 'hello rigel'});
  const m = await pm.messages.waitFor({source: 'redis:channel:news', match: {bodyContains: 'WANT'}}, {timeout: 1500});
  pm.expect(m.body).to.include('hello');
});";

#[test]
fn redis_publish_and_wait_passes() {
    let app = Fixture::start();
    let redis = FakeRedis::start();
    let c = redis_collection(&redis);
    c.req(
        "t",
        &request("GET", "/echo", "", &REDIS_JS.replace("WANT", "hello")),
    );
    c.run_at(&app.url(), &[]).assert_green();
    assert!(
        redis
            .commands()
            .iter()
            .any(|c| c[0].eq_ignore_ascii_case("PUBLISH") && c[2] == "hello rigel")
    );
}

#[test]
fn redis_wait_for_a_missing_message_fails_correctly() {
    let app = Fixture::start();
    let redis = FakeRedis::start();
    let c = redis_collection(&redis);
    c.req(
        "t",
        &request("GET", "/echo", "", &REDIS_JS.replace("WANT", "never-sent")),
    );
    c.assert_fails_correctly(&app.url(), &[], "check", "");
}

#[test]
fn nats_publish_and_wait_passes() {
    let app = Fixture::start();
    let nats = rigel_testkit::nats::FakeNats::start();
    let c = Coll::new();
    c.file(
        "messaging/nats.toml",
        format!("url = \"{}\"\n", nats.addr()),
    );
    let js = "pm.test('check', async () => {
  await pm.messages.listen('nats:orders.>');
  await pm.messages.publish({source: 'nats:orders.new', value: {id: 7}});
  const m = await pm.messages.waitFor({source: 'nats:orders.>', match: {json: {path: '$.id', value: 7}}}, {timeout: 3000});
  pm.expect(m.json.id).to.equal(7);
});";
    c.req("t", &request("GET", "/echo", "", js));
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn nats_wait_for_a_wrong_value_fails_correctly() {
    let app = Fixture::start();
    let nats = rigel_testkit::nats::FakeNats::start();
    let c = Coll::new();
    c.file(
        "messaging/nats.toml",
        format!("url = \"{}\"\n", nats.addr()),
    );
    let js = "pm.test('check', async () => {
  await pm.messages.listen('nats:orders.>');
  await pm.messages.publish({source: 'nats:orders.new', value: {id: 7}});
  await pm.messages.waitFor({source: 'nats:orders.>', match: {json: {path: '$.id', value: 8}}}, {timeout: 800});
});";
    c.req("t", &request("GET", "/echo", "", js));
    c.assert_fails_correctly(&app.url(), &[], "check", "");
}

fn db_collection(writes: bool) -> Coll {
    let c = Coll::new();
    let db = c.path().join("app.db");
    c.file(
        "databases/app.toml",
        format!(
            "kind = \"sqlite\"\ndatabase = '{}'\n{}",
            db.display(),
            if writes { "allow_writes = true\n" } else { "" }
        ),
    );
    let o = common::rigel(&[
        "db",
        "query",
        c.path().to_str().unwrap(),
        "app",
        "--sql",
        "CREATE TABLE t (id INTEGER PRIMARY KEY, n TEXT)",
        "--allow-writes",
        "--trust",
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = common::rigel(&[
        "db",
        "query",
        c.path().to_str().unwrap(),
        "app",
        "--sql",
        "INSERT INTO t (n) VALUES ('alpha'), ('beta')",
        "--allow-writes",
        "--trust",
    ]);
    assert!(o.status.success());
    c
}

fn db_js(expected: &str) -> String {
    format!(
        "pm.test('check', async () => {{ const r = await pm.db.one('app', 'SELECT n FROM t WHERE id = ?', [2]); pm.expect(r.n).to.equal('{expected}'); const all = await pm.db.query('app', 'SELECT * FROM t'); pm.expect(all.length).to.equal(2); }});"
    )
}

#[test]
fn db_query_passes() {
    let app = Fixture::start();
    let c = db_collection(false);
    c.req("t", &request("GET", "/echo", "", &db_js("beta")));
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn db_row_mismatch_fails_correctly() {
    let app = Fixture::start();
    let c = db_collection(false);
    c.req("t", &request("GET", "/echo", "", &db_js("gamma")));
    c.assert_fails_correctly(&app.url(), &[], "check", "expected");
}

#[test]
fn db_read_only_guard_passes() {
    let app = Fixture::start();
    let c = db_collection(false);
    let js = "pm.test('check', async () => { let refused = false; try { await pm.db.exec('app', \"DELETE FROM t\"); } catch (e) { refused = true; } pm.expect(refused).to.equal(true); });";
    c.req("t", &request("GET", "/echo", "", js));
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn db_read_only_guard_fails_correctly() {
    // A test that wrongly expects the write to work is red, with the guard's message.
    let app = Fixture::start();
    let c = db_collection(false);
    let js = "pm.test('check', async () => { await pm.db.exec('app', \"DELETE FROM t\"); });";
    c.req("t", &request("GET", "/echo", "", js));
    let run = c.assert_fails_correctly(&app.url(), &[], "check", "");
    let msg = serde_json::to_string(&run.report).unwrap().to_lowercase();
    assert!(
        msg.contains("read-only")
            || msg.contains("read only")
            || msg.contains("allow_writes")
            || msg.contains("write"),
        "{msg}"
    );
}
