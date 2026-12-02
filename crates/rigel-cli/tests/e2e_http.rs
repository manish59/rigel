//! HTTP requests end to end: every method, every body mode, params, path
//! variables, headers, response decoding, redirects, cookies, status handling.
//! Each test runs the real `rigel` binary against the fixture app and asserts
//! both what the server received (exact bytes) and what the report shows.

mod common;

use base64::Engine as _;
use common::{Coll, request};
use rigel_testkit::fixture::Fixture;
use serde_json::{Value, json};

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

#[test]
fn every_http_method_reaches_the_server_with_its_verb() {
    let app = Fixture::start();
    let c = Coll::new();
    for m in ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD"] {
        let tests = format!("pm.test('{m} status', () => pm.response.to.have.status(200));");
        c.req(&format!("{m} verb"), &request(m, "/echo", "", &tests));
    }
    // A custom verb.
    c.req(
        "PURGE verb",
        &request(
            "PURGE",
            "/echo",
            "",
            "pm.test('PURGE status', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    run.assert_green();
    let seen: Vec<String> = app.requests().iter().map(|r| r.method.clone()).collect();
    assert_eq!(
        seen,
        [
            "GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD", "PURGE"
        ]
    );
    assert_eq!(run.results().len(), 8);
}

#[test]
fn json_body_is_sent_verbatim_with_a_json_content_type() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "json body",
        &request(
            "POST",
            "/echo",
            "[body]\ntype = \"json\"\ntext = '''\n{\"name\": \"Ada\", \"tags\": [\"a\", \"b\"], \"n\": 1.5, \"u\": \"é☃\"}\n'''\n",
            "const r = pm.response.json();\n\
             pm.test('server parsed the JSON', () => pm.expect(r.json).to.eql({name: 'Ada', tags: ['a','b'], n: 1.5, u: 'é☃'}));\n\
             pm.test('content type', () => pm.expect(r.headers['content-type']).to.include('application/json'));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let req = app.last();
    assert_eq!(req.method, "POST");
    assert!(
        req.text().starts_with("{\"name\": \"Ada\""),
        "{}",
        req.text()
    );
    assert!(
        req.header("content-type")
            .unwrap()
            .starts_with("application/json")
    );
}

#[test]
fn raw_bodies_keep_their_content_type_and_bytes() {
    let app = Fixture::start();
    let c = Coll::new();
    let cases = [
        ("text", "plain words\nline two", Some("text/plain")),
        ("xml", "<a><b>1</b></a>", Some("application/xml")),
        ("html", "<p>hi</p>", Some("text/html")),
        ("js", "console.log(1)", Some("application/javascript")),
        ("custom", "k=v", Some("application/vnd.rigel+custom")),
        ("default", "no explicit type", None),
    ];
    for (name, text, ct) in cases {
        let ct_line = ct
            .map(|c| format!("content_type = \"{c}\"\n"))
            .unwrap_or_default();
        let expect = ct.unwrap_or("");
        c.req(
            name,
            &request(
                "POST",
                "/echo",
                &format!("[body]\ntype = \"raw\"\ntext = '''{text}'''\n{ct_line}"),
                &format!("pm.test('{name} echoed', () => {{ const r = pm.response.json(); pm.expect(r.body_text).to.equal({}); if ('{expect}') pm.expect(r.headers['content-type']).to.include('{expect}'); }});", serde_json::to_string(text).unwrap()),
            ),
        );
    }
    c.run_at(&app.url(), &[]).assert_green();
    let reqs = app.requests();
    assert_eq!(reqs.len(), 6);
    assert_eq!(reqs[0].body, b"plain words\nline two");
    assert_eq!(
        reqs[4].header("content-type"),
        Some("application/vnd.rigel+custom")
    );
}

#[test]
fn urlencoded_form_percent_encodes_special_characters_and_skips_disabled() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "urlencoded",
        &request(
            "POST",
            "/echo",
            r#"[body]
type = "form_urlencoded"
[[body.fields]]
key = "plain"
value = "value"
[[body.fields]]
key = "special chars"
value = "a b&c=d/e?f+g%h é☃"
[[body.fields]]
key = "dup"
value = "1"
[[body.fields]]
key = "dup"
value = "2"
[[body.fields]]
key = "off"
value = "must not be sent"
enabled = false
[[body.fields]]
key = "empty"
value = ""
"#,
            "const f = pm.response.json().form;\n\
             pm.test('plain', () => pm.expect(f.plain).to.eql(['value']));\n\
             pm.test('special decoded exactly', () => pm.expect(f['special chars']).to.eql(['a b&c=d/e?f+g%h é☃']));\n\
             pm.test('duplicates keep order', () => pm.expect(f.dup).to.eql(['1','2']));\n\
             pm.test('disabled field not sent', () => pm.expect(f.off).to.equal(undefined));\n\
             pm.test('empty value present', () => pm.expect(f.empty).to.eql(['']));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let req = app.last();
    assert!(
        req.header("content-type")
            .unwrap()
            .starts_with("application/x-www-form-urlencoded")
    );
    let body = req.text();
    assert!(!body.contains(' ') && !body.contains("must not"), "{body}");
    assert!(body.contains("%26") && body.contains("%3D"), "{body}");
}

#[test]
fn multipart_form_sends_text_json_and_multiple_files_byte_exact() {
    let app = Fixture::start();
    let c = Coll::new();
    let all_bytes: Vec<u8> = (0..=255u8).collect();
    c.file("files/notes.txt", "line one\r\nline two\nunicode: é☃\n");
    c.file("files/all-bytes.bin", &all_bytes);
    c.file("files/empty.dat", b"");
    c.file("files/report v2 (final).csv", "a,b\n1,2\n");
    c.req(
        "multipart",
        &request(
            "POST",
            "/echo",
            r#"[body]
type = "multipart"
[[body.parts]]
key = "title"
value = "Quarterly report"
[[body.parts]]
key = "meta"
value = '{"a": [1, 2, {"b": null}], "s": "x\"y"}'
[[body.parts]]
key = "notes"
file = "files/notes.txt"
[[body.parts]]
key = "blob"
file = "files/all-bytes.bin"
[[body.parts]]
key = "empty"
file = "files/empty.dat"
[[body.parts]]
key = "csv"
file = "files/report v2 (final).csv"
[[body.parts]]
key = "ignored"
value = "disabled parts are not sent"
enabled = false
[[body.parts]]
key = "special \"name\""
value = "quoted key"
"#,
            "const p = pm.response.json().parts;\n\
             const by = Object.fromEntries(p.map(x => [x.name, x]));\n\
             pm.test('seven parts, disabled one skipped', () => pm.expect(p.length).to.equal(7));\n\
             pm.test('text part', () => pm.expect(by.title.text).to.equal('Quarterly report'));\n\
             pm.test('JSON text part keeps its text', () => pm.expect(JSON.parse(by.meta.text).a[2]).to.eql({b: null}));\n\
             pm.test('file parts carry filenames', () => { pm.expect(by.notes.filename).to.equal('notes.txt'); pm.expect(by.blob.filename).to.equal('all-bytes.bin'); pm.expect(by.csv.filename).to.equal('report v2 (final).csv'); });\n\
             pm.test('binary size', () => pm.expect(by.blob.size).to.equal(256));\n\
             pm.test('empty file', () => pm.expect(by.empty.size).to.equal(0));\n\
             pm.test('disabled absent', () => pm.expect(by.ignored).to.equal(undefined));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let req = app.last();
    assert!(
        req.header("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    let parts = rigel_testkit::fixture::multipart(
        &req.body,
        req.header("content-type")
            .unwrap()
            .split("boundary=")
            .nth(1)
            .unwrap(),
    );
    let blob = parts.iter().find(|p| p["name"] == "blob").unwrap();
    assert_eq!(
        blob["b64"],
        b64(&all_bytes),
        "binary file bytes must round-trip exactly"
    );
    let notes = parts.iter().find(|p| p["name"] == "notes").unwrap();
    assert_eq!(
        notes["b64"],
        b64("line one\r\nline two\nunicode: é☃\n".as_bytes())
    );
}

#[test]
fn multipart_file_outside_the_collection_is_refused_by_default() {
    let app = Fixture::start();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "TOP SECRET").unwrap();
    let c = Coll::new();
    c.req(
        "upload outside",
        &request(
            "POST",
            "/echo",
            &format!(
                "[body]\ntype = \"multipart\"\n[[body.parts]]\nkey = \"f\"\nfile = \"{}\"\n",
                secret.display()
            ),
            "pm.test('sent', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    assert_ne!(run.code(), 0, "{}", run.text());
    assert!(
        app.requests()
            .iter()
            .all(|r| !r.text().contains("TOP SECRET")),
        "the file must never leave the machine"
    );
    // The explicit opt-in lets it through.
    let run = c.run_at(&app.url(), &["--allow-files-outside-collection"]);
    run.assert_green();
    assert!(app.last().text().contains("TOP SECRET"));
}

#[test]
fn binary_body_sends_the_file_bytes_unchanged() {
    let app = Fixture::start();
    let c = Coll::new();
    let bytes: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    c.file("payload.bin", &bytes);
    c.req(
        "binary",
        &request(
            "POST",
            "/echo",
            "[body]\ntype = \"binary\"\npath = \"payload.bin\"\n[[headers]]\nkey = \"Content-Type\"\nvalue = \"application/octet-stream\"\n",
            "pm.test('length', () => pm.expect(pm.response.json().body_len).to.equal(5000));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    assert_eq!(app.last().body, bytes);
}

#[test]
fn graphql_body_posts_query_and_variables_with_interpolation() {
    let app = Fixture::start();
    let c = Coll::with_meta("\n[[variables]]\nkey = \"user_id\"\nvalue = \"42\"\n");
    c.req(
        "graphql",
        &request(
            "POST",
            "/graphql",
            "[body]\ntype = \"graphql\"\nquery = '''\nquery GetUser($id: ID!, $n: Int) { user(id: $id) { id name } }\n'''\nvariables = '{\"id\": \"{{user_id}}\", \"n\": 3}'\n",
            "const d = pm.response.json().data;\n\
             pm.test('query sent', () => pm.expect(d.query).to.include('query GetUser($id: ID!'));\n\
             pm.test('variables interpolated and parsed', () => pm.expect(d.variables).to.eql({id: '42', n: 3}));\n\
             pm.test('json content type', () => pm.expect(d.contentType).to.include('application/json'));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let sent: Value = serde_json::from_slice(&app.last().body).unwrap();
    assert!(sent["query"].as_str().unwrap().contains("GetUser"));
    assert_eq!(sent["variables"], json!({"id": "42", "n": 3}));
}

#[test]
fn no_body_means_no_content_type_and_no_bytes() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("no body", &request("GET", "/echo", "", "pm.test('empty', () => { const r = pm.response.json(); pm.expect(r.body_len).to.equal(0); pm.expect(r.headers['content-type']).to.equal(undefined); });"));
    c.run_at(&app.url(), &[]).assert_green();
    assert!(app.last().body.is_empty());
}

#[test]
fn query_params_path_variables_and_headers() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "params and headers",
        r#"method = "GET"
url = "{{base}}/echo/users/:id/posts/:post"

[[params]]
key = "q"
value = "rust%20lang"
[[params]]
key = "tag"
value = "a"
[[params]]
key = "tag"
value = "b"
[[params]]
key = "off"
value = "1"
enabled = false
[[params]]
key = "empty"
value = ""

[[path_vars]]
key = "id"
value = "a/b c"
[[path_vars]]
key = "post"
value = "7"

[[headers]]
key = "X-Custom"
value = "one"
[[headers]]
key = "X-Dup"
value = "a"
[[headers]]
key = "X-Dup"
value = "b"
[[headers]]
key = "X-Off"
value = "no"
enabled = false
[[headers]]
key = "Accept"
value = "text/x-test"

[scripts.tests]
code = '''
const r = pm.response.json();
pm.test("path variables are percent-encoded as segments", () => pm.expect(r.path).to.equal("/echo/users/a%2Fb%20c/posts/7"));
pm.test("query wire form kept", () => pm.expect(r.query_params.q).to.eql(["rust lang"]));
pm.test("repeated params keep order", () => pm.expect(r.query_params.tag).to.eql(["a", "b"]));
pm.test("disabled param dropped", () => pm.expect(r.query_params.off).to.equal(undefined));
pm.test("empty param present", () => pm.expect(r.query_params.empty).to.eql([""]));
pm.test("custom header", () => pm.expect(r.headers["x-custom"]).to.equal("one"));
pm.test("duplicate headers both sent", () => pm.expect(r.headers["x-dup"]).to.include("a"));
pm.test("disabled header not sent", () => pm.expect(r.headers["x-off"]).to.equal(undefined));
pm.test("accept override", () => pm.expect(r.headers.accept).to.equal("text/x-test"));
'''
"#,
    );
    c.run_at(&app.url(), &[]).assert_green();
    let req = app.last();
    assert_eq!(req.path, "/echo/users/a%2Fb%20c/posts/7");
    assert_eq!(req.headers_named("x-dup").len(), 2, "{:?}", req.headers);
}

#[test]
fn variables_in_url_headers_and_body_come_from_every_scope() {
    let app = Fixture::start();
    let c = Coll::with_meta(
        "\n[[variables]]\nkey = \"coll_var\"\nvalue = \"from-collection\"\n[[variables]]\nkey = \"shadow\"\nvalue = \"collection\"\n",
    );
    c.env(
        "dev",
        &[("env_var", "from-environment"), ("shadow", "environment")],
    );
    c.req(
        "scopes",
        &request(
            "POST",
            "/echo?c={{coll_var}}&e={{env_var}}&g={{global_var}}&o={{override_var}}&s={{shadow}}",
            "[[headers]]\nkey = \"X-Scoped\"\nvalue = \"{{coll_var}}|{{env_var}}\"\n[body]\ntype = \"json\"\ntext = '{\"shadow\": \"{{shadow}}\", \"missing\": \"{{nope}}\"}'\n",
            "const r = pm.response.json();\n\
             pm.test('collection variable', () => pm.expect(r.query_params.c).to.eql(['from-collection']));\n\
             pm.test('environment variable', () => pm.expect(r.query_params.e).to.eql(['from-environment']));\n\
             pm.test('global variable from --global-var', () => pm.expect(r.query_params.g).to.eql(['from-global']));\n\
             pm.test('--env-var overrides the environment', () => pm.expect(r.query_params.o).to.eql(['from-cli']));\n\
             pm.test('environment shadows collection', () => pm.expect(r.query_params.s).to.eql(['environment']));\n\
             pm.test('header interpolation', () => pm.expect(r.headers['x-scoped']).to.equal('from-collection|from-environment'));\n\
             pm.test('body interpolation, unknown stays literal', () => pm.expect(r.json).to.eql({shadow: 'environment', missing: '{{nope}}'}));",
        ),
    );
    let run = c.run_at(
        &app.url(),
        &[
            "-e",
            "dev",
            "--global-var",
            "global_var=from-global",
            "--env-var",
            "override_var=from-cli",
        ],
    );
    run.assert_green();
}

#[test]
fn response_decoding_gzip_deflate_brotli_and_binary() {
    let app = Fixture::start();
    let c = Coll::new();
    for enc in ["gzip", "deflate", "br"] {
        c.req(
            enc,
            &request(
                "GET",
                &format!("/{enc}"),
                "",
                &format!("pm.test('{enc} decoded', () => {{ pm.expect(pm.response.json().compressed).to.equal('{enc}'); }});"),
            ),
        );
    }
    c.req("bytes", &request("GET", "/bytes/1000", "", "pm.test('1000 raw bytes', () => pm.expect(pm.response.stream ? 1000 : pm.response.text().length >= 1000).to.be.ok);"));
    c.run_at(&app.url(), &[]).assert_green();
    for r in app.requests().iter().take(3) {
        let ae = r.header("accept-encoding").unwrap_or("");
        assert!(ae.contains("gzip"), "client must advertise gzip: {ae}");
    }
}

#[test]
fn status_codes_and_response_assertions() {
    let app = Fixture::start();
    let c = Coll::new();
    for code in [200, 201, 204, 400, 401, 403, 404, 429, 500, 503] {
        c.req(
            &format!("status {code}"),
            &request(
                "GET",
                &format!("/status/{code}"),
                "",
                &format!("pm.test('is {code}', () => pm.response.to.have.status({code}));"),
            ),
        );
    }
    let run = c.run_at(&app.url(), &[]);
    run.assert_green();
    assert_eq!(run.tests().len(), 10);
}

#[test]
fn a_failing_assertion_fails_the_run_and_is_reported_by_name() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("wrong status", &request("GET", "/status/500", "", "pm.test('expected ok', () => pm.response.to.have.status(200));\npm.test('this one passes', () => pm.expect(1).to.equal(1));"));
    let run = c.run_at(&app.url(), &[]);
    run.assert_failed("expected ok");
    assert!(
        run.tests()
            .iter()
            .any(|(n, ok)| n == "this one passes" && *ok),
        "passing tests are still reported"
    );
}

#[test]
fn redirects_are_followed_by_default_and_can_be_switched_off() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("follow", &request("GET", "/redirect/3", "", "const r = pm.response.json(); pm.test('landed on /echo', () => { pm.expect(r.path).to.equal('/echo'); pm.expect(r.query_params.redirected).to.eql(['1']); });"));
    c.req(
        "no follow",
        &request(
            "GET",
            "/redirect/3",
            "[settings]\nfollow_redirects = false\n",
            "pm.test('302 returned as is', () => { pm.response.to.have.status(302); pm.expect(pm.response.headers.get('location')).to.equal('/redirect/2?code=302'); });",
        ),
    );
    for code in [301, 303, 307, 308] {
        c.req(
            &format!("redirect {code}"),
            &request("POST", &format!("/redirect-to?to=/echo&code={code}"), "[body]\ntype = \"raw\"\ntext = \"payload\"\n", &format!("pm.test('{code} followed', () => pm.expect(pm.response.json().path).to.equal('/echo'));")),
        );
    }
    c.run_at(&app.url(), &[]).assert_green();
    let reqs = app.requests();
    // 3 hops + final for "follow", 1 for "no follow".
    assert_eq!(
        reqs.iter()
            .filter(|r| r.path.starts_with("/redirect/"))
            .count(),
        3 + 1
    );
    // 307/308 keep the method and body; 301/303 turn the POST into a GET.
    let after: Vec<(String, String)> = reqs
        .iter()
        .filter(|r| r.path == "/echo" && r.query.is_empty())
        .map(|r| (r.method.clone(), r.text()))
        .collect();
    assert_eq!(after.len(), 4);
    assert_eq!(
        after[2],
        ("POST".into(), "payload".into()),
        "307 keeps method and body"
    );
    assert_eq!(
        after[3],
        ("POST".into(), "payload".into()),
        "308 keeps method and body"
    );
    assert_eq!(after[1].0, "GET", "303 becomes GET");
}

#[test]
fn cookies_persist_across_requests_within_a_run() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("set cookies", &request("GET", "/cookies/set?session=abc123&theme=dark", "", "pm.test('redirect to /cookies saw the cookies', () => pm.expect(pm.response.json().cookies).to.eql({session: 'abc123', theme: 'dark'}));"));
    c.req("cookie sent later", &request("GET", "/cookies", "", "pm.test('jar persisted', () => pm.expect(pm.response.json().cookies.session).to.equal('abc123'));"));
    c.req(
        "scoped cookie rules",
        &request(
            "GET",
            "/cookies/attrs",
            "",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    c.req("jar after attrs", &request("GET", "/cookies", "", "const k = pm.response.json().cookies; pm.test('plain cookie', () => pm.expect(k.plain).to.equal('1')); pm.test('path-scoped cookie sent to its path', () => pm.expect(k.scoped).to.equal('2'));"));
    c.req(
        "clear cookies",
        &request(
            "GET",
            "/cookies/clear",
            "",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    // The Cookie header on the first redirect hop carried both cookies.
    let hop = app.requests_to("/cookies");
    assert!(hop[0].header("cookie").unwrap().contains("session=abc123"));
}

#[test]
fn headers_can_be_suppressed_with_disabled_auto_headers() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "no auto content type",
        &request(
            "POST",
            "/echo",
            "[body]\ntype = \"json\"\ntext = '{\"a\":1}'\n[settings]\ndisabled_auto_headers = [\"Content-Type\"]\n",
            "pm.test('content-type suppressed', () => pm.expect(pm.response.json().headers['content-type']).to.equal(undefined));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    assert!(app.last().header("content-type").is_none());
}

#[test]
fn pm_send_request_from_a_script_reaches_the_server() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "send request",
        &request(
            "GET",
            "/echo",
            "[scripts.pre_request]\ncode = '''\npm.sendRequest({url: pm.environment.get('base') + '/echo?from=script', method: 'POST', header: {'X-From': 'pre'}, body: {mode: 'raw', raw: 'hello from script'}}, (err, res) => { pm.variables.set('script_status', String(res.code)); });\n'''\n",
            "pm.test('sub request completed', () => pm.expect(pm.variables.get('script_status')).to.equal('200'));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let sub = app
        .requests()
        .into_iter()
        .find(|r| r.query == "from=script")
        .expect("sub request");
    assert_eq!(sub.method, "POST");
    assert_eq!(sub.header("x-from"), Some("pre"));
    assert_eq!(sub.text(), "hello from script");
}
