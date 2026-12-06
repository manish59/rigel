//! `pm.sendRequest` and `pm.cookies` through the runner, against wiremock.

use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, Request, Script, ScriptLang, Scripts};
use rigel_script::{Limits, TestStatus};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn collection(root: &std::path::Path, reqs: Vec<Request>) -> rigel_model::Collection {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Host".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    for (i, mut r) in reqs.into_iter().enumerate() {
        r.seq = i as u32 + 1;
        save_request(&root.join(format!("r{i}.req.toml")), &r).unwrap();
    }
    rigel_model::fs::load_collection(root).unwrap()
}

#[tokio::test]
async fn send_request_feeds_the_main_request_and_shares_cookies() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", "sid=xyz; Path=/")
                .set_body_json(serde_json::json!({ "token": "t-123" })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/main"))
        .and(header("authorization", "Bearer t-123"))
        .and(header("cookie", "sid=xyz"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let mut req = Request::new("Main", "GET", format!("{}/main", server.uri()));
    req.scripts.pre_request = js(&format!(
        r#"
        pm.sendRequest({{ url: "{base}/token", method: "POST" }}, (err, res) => {{
            pm.variables.set("token", res.json().token);
            pm.request.headers.upsert({{ key: "Authorization", value: "Bearer " + res.json().token }});
        }});
        "#,
        base = server.uri()
    ));
    req.scripts.tests = js(r#"
        pm.test("status", () => pm.response.to.have.status(200));
        pm.test("cookie from sendRequest is in the shared jar", () => {
            pm.expect(pm.cookies.get("sid")).to.equal("xyz");
            pm.expect(pm.cookies.has("sid")).to.be.true;
        });
        pm.cookies.jar().set(pm.request.url.toString(), "extra", "1", () => {
            pm.test("jar set", () => pm.expect(pm.cookies.toObject()).to.eql({ sid: "xyz", extra: "1" }));
            pm.cookies.jar().unset(pm.request.url.toString(), "sid", () =>
                pm.test("jar unset", () => pm.expect(pm.cookies.has("sid")).to.be.false));
        });
        pm.test("inside async test", async () => {
            const res = await pm.sendRequest({ url: pm.request.url.toString().replace("/main", "/token"), method: "POST" });
            pm.expect(res.code).to.equal(200);
        });
    "#);

    let dir = project_dir();
    let col = collection(dir.path(), vec![req]);
    let summary = Runner::default()
        .run(&col, &RunOptions::default(), |_| {})
        .await;
    let r = &summary.results[0];
    assert_eq!(r.error, None, "{r:#?}");
    assert_eq!(r.tests.len(), 5, "{:#?}", r.tests);
    for t in &r.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
}

/// The per-script `pm.sendRequest` cap. Uses a generous script timeout so a slow or loaded
/// machine cannot trip the deadline and add denials of its own: only the limit is counted.
#[tokio::test]
async fn send_limit_applies() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut limited = Request::new("Limited", "GET", format!("{}/ok", server.uri()));
    limited.scripts.tests = js(&format!(
        r#"
        let denied = 0;
        for (let i = 0; i < 22; i++) pm.sendRequest("{base}/ok", (e) => {{
            if (e && /limit exceeded/.test(e.message)) denied++;
        }});
        pm.test("limit", async () => {{ await null; await null; pm.expect(denied).to.equal(2); }});
        "#,
        base = server.uri()
    ));
    let dir = project_dir();
    let col = collection(dir.path(), vec![limited]);
    let opts = RunOptions {
        script_limits: Limits {
            timeout: std::time::Duration::from_secs(60),
            ..Default::default()
        },
        ..Default::default()
    };
    let summary = Runner::default().run(&col, &opts, |_| {}).await;
    let limited = &summary.results[0];
    assert_eq!(limited.error, None);
    assert_eq!(limited.tests[0].status, TestStatus::Passed, "{limited:#?}");
}

/// A slow `pm.sendRequest` is cut off by the script deadline instead of hanging the run.
#[tokio::test]
async fn send_deadline_applies() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/slow"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(5)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut slow = Request::new("Slow", "GET", format!("{}/ok", server.uri()));
    slow.scripts.tests = js(&format!(
        r#"pm.sendRequest("{}/slow", (e) => pm.test("timed out", () => pm.expect(e).to.be.ok));"#,
        server.uri()
    ));
    let dir = project_dir();
    let col = collection(dir.path(), vec![slow]);
    let opts = RunOptions {
        script_limits: Limits {
            timeout: std::time::Duration::from_millis(500),
            ..Default::default()
        },
        ..Default::default()
    };
    let start = std::time::Instant::now();
    let summary = Runner::default().run(&col, &opts, |_| {}).await;
    assert!(start.elapsed() < std::time::Duration::from_secs(4));
    let slow = &summary.results[0];
    assert_eq!(slow.error, None, "{slow:#?}");
    assert_eq!(slow.tests[0].status, TestStatus::Passed, "{slow:#?}");
}

async fn run_one(req: Request) -> rigel_engine::RunSummary {
    let dir = project_dir();
    let col = collection(dir.path(), vec![req]);
    Runner::default()
        .run(&col, &RunOptions::default(), |_| {})
        .await
}

#[tokio::test]
async fn pre_request_body_update_changes_the_sent_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/b"))
        .and(wiremock::matchers::body_string(r#"{"name":"Ada"}"#))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let mut req = Request::new("B", "POST", format!("{}/b", server.uri()));
    req.body = rigel_model::Body::Json {
        text: r#"{"name":"orig"}"#.into(),
    };
    req.scripts.pre_request = js(r#"pm.request.body.update(JSON.stringify({ name: "Ada" }));"#);
    let s = run_one(req).await;
    assert_eq!(s.results[0].status, Some(200), "{:?}", s.results[0]);
}

#[tokio::test]
async fn pre_request_body_raw_assignment_changes_the_sent_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::body_string("hello"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let mut req = Request::new("B", "POST", format!("{}/b", server.uri()));
    req.body = rigel_model::Body::Raw {
        text: "orig".into(),
        content_type: None,
    };
    req.scripts.pre_request = js(r#"pm.request.body.raw = "hello";"#);
    let s = run_one(req).await;
    assert_eq!(s.results[0].status, Some(200), "{:?}", s.results[0]);
}

#[tokio::test]
async fn pre_request_body_update_works_when_the_request_has_no_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::body_string("made-up"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let req_url = format!("{}/b", server.uri());
    let mut req = Request::new("B", "POST", req_url);
    req.scripts.pre_request = js(r#"pm.request.body.update("made-up");"#);
    let s = run_one(req).await;
    assert_eq!(s.results[0].status, Some(200), "{:?}", s.results[0]);
}

#[tokio::test]
async fn pre_request_headers_and_url_changes_are_sent() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/new"))
        .and(header("x-added", "1"))
        .and(header("x-upserted", "2"))
        .and(wiremock::matchers::query_param("q", "9"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let mut req = Request::new("H", "GET", format!("{}/old", server.uri()));
    req.headers.push(rigel_model::KeyValue {
        key: "X-Gone".into(),
        value: "1".into(),
        enabled: true,
        description: None,
    });
    req.scripts.pre_request = js(r#"
        pm.request.headers.add({ key: "X-Added", value: "1" });
        pm.request.headers.upsert({ key: "X-Upserted", value: "2" });
        pm.request.headers.remove("X-Gone");
        pm.request.url = pm.request.url.toString().replace("/old", "/new") + "?q=9";
    "#);
    let s = run_one(req).await;
    assert_eq!(s.results[0].status, Some(200), "{:?}", s.results[0]);
}

/// `pm.sendRequest` responses are capped (8 MiB) far below the client-wide limit: the
/// body is copied into the script heap.
#[tokio::test]
async fn send_request_response_is_size_capped() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'a'; 9 * 1024 * 1024]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/small"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let mut r = Request::new("Capped", "GET", format!("{}/small", server.uri()));
    r.scripts.tests = js(&format!(
        r#"
        let big = null, small = null;
        pm.sendRequest("{base}/big", (e, res) => {{ big = {{ e: e ? String(e.message || e) : null, res: !!res }}; }});
        pm.sendRequest("{base}/small", (e, res) => {{ small = {{ e: e, text: res && res.text() }}; }});
        pm.test("big response is refused", async () => {{
            await null; await null;
            pm.expect(big.res).to.equal(false);
            pm.expect(big.e).to.be.a("string");
        }});
        pm.test("small response still works", async () => {{
            await null; await null;
            pm.expect(small.text).to.equal("ok");
        }});
        "#,
        base = server.uri()
    ));
    let dir = project_dir();
    let col = collection(dir.path(), vec![r]);
    let opts = RunOptions {
        script_limits: Limits {
            timeout: std::time::Duration::from_secs(60),
            ..Default::default()
        },
        ..Default::default()
    };
    let summary = Runner::default().run(&col, &opts, |_| {}).await;
    let res = &summary.results[0];
    assert_eq!(res.error, None);
    for t in &res.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
    assert_eq!(res.tests.len(), 2);
}

/// `pm.variables.replaceIn` resolves like a request field: dynamic variables,
/// expressions and nested variables, not only plain names.
#[tokio::test]
async fn replace_in_resolves_dynamic_variables_and_expressions() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut req = Request::new("R", "GET", format!("{}/ok", server.uri()));
    req.scripts.pre_request = js(r#"
        pm.variables.set("n", "3");
        pm.variables.set("inner", "v{{n}}");
        const guid = pm.variables.replaceIn("{{$guid}}");
        pm.test("dynamic", () => pm.expect(guid).to.match(/^[0-9a-f-]{36}$/));
        pm.test("expression", () => pm.expect(pm.variables.replaceIn("{{ n|int + 1 }}")).to.equal("4"));
        pm.test("nested", () => pm.expect(pm.variables.replaceIn("x-{{inner}}")).to.equal("x-v3"));
        pm.test("unknown kept", () => pm.expect(pm.variables.replaceIn("{{nope}}")).to.equal("{{nope}}"));
    "#);
    let dir = project_dir();
    let col = collection(dir.path(), vec![req]);
    let summary = Runner::default()
        .run(&col, &RunOptions::default(), |_| {})
        .await;
    let r = &summary.results[0];
    assert_eq!(r.error, None, "{r:#?}");
    assert_eq!(r.tests.len(), 4, "{:#?}", r.tests);
    for t in &r.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
}

/// A temporary folder that is a Rigel project (bare `rigel-project.toml`; ADR 0030), so
/// collections saved in it load.
fn project_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "t".into(),
            id: "t".into(),
            ..Default::default()
        },
    )
    .unwrap();
    dir
}
