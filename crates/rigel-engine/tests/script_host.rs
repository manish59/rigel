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
            variables: vec![],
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

    let dir = tempfile::tempdir().unwrap();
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

#[tokio::test]
async fn send_limit_and_deadline_apply() {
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

    let mut limited = Request::new("Limited", "GET", format!("{}/ok", server.uri()));
    limited.scripts.tests = js(&format!(
        r#"
        let denied = 0;
        for (let i = 0; i < 22; i++) pm.sendRequest("{base}/ok", (e) => {{ if (e) denied++; }});
        pm.test("limit", async () => {{ await null; await null; pm.expect(denied).to.equal(2); }});
        "#,
        base = server.uri()
    ));
    let mut slow = Request::new("Slow", "GET", format!("{}/ok", server.uri()));
    slow.scripts.tests = js(&format!(
        r#"pm.sendRequest("{}/slow", (e) => pm.test("timed out", () => pm.expect(e).to.be.ok));"#,
        server.uri()
    ));

    let dir = tempfile::tempdir().unwrap();
    let col = collection(dir.path(), vec![limited, slow]);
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
    let limited = &summary.results[0];
    assert_eq!(limited.error, None);
    assert_eq!(limited.tests[0].status, TestStatus::Passed, "{limited:#?}");
    let slow = &summary.results[1];
    assert_eq!(slow.error, None, "{slow:#?}");
    assert_eq!(slow.tests[0].status, TestStatus::Passed, "{slow:#?}");
}
