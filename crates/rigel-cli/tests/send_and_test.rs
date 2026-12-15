//! `rigel send`, `rigel test <path>` and `rigel run --parallel/--shard`.

use std::process::{Command, Output};

use rigel_model::fs::{save_collection_meta, save_folder_meta, save_request};
use rigel_model::{Auth, CollectionMeta, FolderMeta, Request, Scripts};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn rigel(args: Vec<String>) -> Output {
    tokio::task::spawn_blocking(move || rigel_isolated().args(&args).output().unwrap())
        .await
        .unwrap()
}

fn v(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap()
}

fn envelope(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stdout)))
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/1"))
        .and(header("x-a", "b"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": 1, "name": "ada" })),
        )
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(path("/users"))
        .and(header("authorization", "Bearer abc"))
        .and(body_json(serde_json::json!({ "name": "grace" })))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({ "id": 2 })))
        .mount(&s)
        .await;
    s
}

#[tokio::test]
async fn send_checks_expectations_and_prints_an_envelope() {
    let s = server().await;
    let url = format!("{}/users/1", s.uri());
    let o = rigel(v(&[
        "send",
        "GET",
        &url,
        "-H",
        "X-A: b",
        "--expect",
        "status=200",
        "--expect",
        "json $.id exists",
        "--expect",
        "json $.name = \"ada\"",
        "--expect",
        "header content-type contains json",
        "--json",
    ]))
    .await;
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let e = envelope(&o);
    assert_eq!(e["command"], "send");
    assert_eq!(e["ok"], true);
    assert_eq!(e["data"]["status"], 200);
    assert_eq!(e["data"]["json"]["name"], "ada");
    assert_eq!(e["data"]["expectations"].as_array().unwrap().len(), 4);
    assert!(
        e["data"]["expectations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["ok"] == true)
    );

    // A failing expectation exits 1 and says why.
    let o = rigel(v(&[
        "send",
        &url,
        "-H",
        "X-A: b",
        "--expect",
        "status=404",
        "--expect",
        "json $.id = 9",
        "--json",
    ]))
    .await;
    assert_eq!(code(&o), 1);
    let e = envelope(&o);
    assert_eq!(e["ok"], false);
    let msg = e["data"]["expectations"][0]["message"].as_str().unwrap();
    assert!(msg.contains("expected 404, got 200"), "{msg}");
    assert_eq!(e["data"]["expectations"][1]["ok"], false);
}

#[tokio::test]
async fn send_posts_a_body_file_with_auth_and_variables() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    let body = dir.path().join("body.json");
    std::fs::write(&body, r#"{"name": "grace"}"#).unwrap();
    let o = rigel(v(&[
        "send",
        "POST",
        &format!("{}/users", s.uri()),
        "-d",
        &format!("@{}", body.display()),
        "--auth",
        "bearer:{{token}}",
        "--env-var",
        "token=abc",
        "--expect",
        "status=201",
        "--json",
    ]))
    .await;
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(envelope(&o)["data"]["status"], 201);
}

#[tokio::test]
async fn send_runs_a_request_file_from_a_collection() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "C".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "Test".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut r = Request::new("Get", "GET", "{{base}}/users/1");
    r.headers = vec![rigel_model::KeyValue::new("X-A", "b")];
    save_request(&dir.path().join("users/get.req.toml"), &r).unwrap();
    let file = dir.path().join("users/get.req.toml");
    let o = rigel(v(&[
        "send",
        file.to_str().unwrap(),
        "--env-var",
        &format!("base={}", s.uri()),
        "--expect",
        "json $.name = ada",
        "--json",
    ]))
    .await;
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(envelope(&o)["data"]["json"]["id"], 1);
}

#[tokio::test]
async fn send_exit_codes_for_usage_and_network_errors() {
    let o = rigel(v(&[
        "send",
        "GET",
        "http://x.invalid/",
        "--expect",
        "nonsense",
        "--json",
    ]))
    .await;
    assert_eq!(code(&o), 2);
    let o = rigel(v(&["send", "FETCH", "http://x.invalid/", "--json"])).await;
    assert_eq!(code(&o), 2);
    // Nothing listens on a port that was just released.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let o = rigel(v(&["send", &format!("http://127.0.0.1:{port}/"), "--json"])).await;
    assert_eq!(code(&o), 3, "{}", String::from_utf8_lossy(&o.stdout));
}

#[tokio::test]
async fn test_command_runs_code_first_files_and_writes_junit() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "pong": true })))
        .mount(&s)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let tests = dir.path().join("tests");
    std::fs::create_dir_all(&tests).unwrap();
    std::fs::write(
        tests.join("ping.test.js"),
        format!(
            r#"
describe("ping", () => {{
  test("pongs", async () => {{
    const r = await rigel.request("{}/ping");
    expect(r.json.pong).toBe(true);
  }});
  test("fails on purpose", () => {{ expect("a").toBe("b"); }});
}});
"#,
            s.uri()
        ),
    )
    .unwrap();
    std::fs::write(
        tests.join("ignored.js"),
        "throw new Error('not a test file');",
    )
    .unwrap();
    let xml = dir.path().join("out.xml");
    let o = rigel(v(&[
        "test",
        tests.to_str().unwrap(),
        "--trust",
        "-r",
        "junit",
        "--report-junit",
        xml.to_str().unwrap(),
    ]))
    .await;
    assert_eq!(code(&o), 1, "{}", String::from_utf8_lossy(&o.stderr));
    let xml = std::fs::read_to_string(xml).unwrap();
    assert!(
        xml.contains("ping &gt; pongs") || xml.contains("ping > pongs"),
        "{xml}"
    );
    assert!(xml.contains("<failure"), "{xml}");
    assert!(!xml.contains("ignored.js"));

    // Filtering with --grep leaves only the passing test: exit 0.
    let o = rigel(v(&[
        "test",
        tests.to_str().unwrap(),
        "--trust",
        "--grep",
        "pongs",
        "--json",
    ]))
    .await;
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(envelope(&o)["data"]["stats"]["tests_passed"], 1);

    // Without trust, test files (which are scripts) refuse to run.
    let o = rigel(v(&["test", tests.to_str().unwrap()])).await;
    assert_eq!(code(&o), 4, "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("not trusted"));

    // `rigel test auth` is still a subcommand.
    let o = rigel(v(&["test", "auth", "--help"])).await;
    assert_eq!(code(&o), 0);
}

#[tokio::test]
async fn run_supports_parallel_scope_shard_and_many_collections() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&s)
        .await;
    let root = tempfile::tempdir().unwrap();
    let make = |name: &str| {
        let dir = root.path().join(name);
        save_collection_meta(
            &dir,
            &CollectionMeta {
                network: Default::default(),
                git: Default::default(),
                name: name.into(),
                format: 1,
                description: None,
                auth: Auth::None,
                scripts: Scripts::default(),
            },
        )
        .unwrap();
        rigel_model::project::save_project(
            &dir,
            &rigel_model::project::ProjectMeta {
                name: "Test".into(),
                ..Default::default()
            },
        )
        .unwrap();
        save_folder_meta(
            &dir.join("f"),
            &FolderMeta {
                parallel: true,
                ..Default::default()
            },
        )
        .unwrap();
        for i in 1..=4 {
            let r = Request::new(format!("r{i}"), "GET", format!("{}/x{i}", s.uri()));
            save_request(&dir.join(format!("f/r{i}.req.toml")), &r).unwrap();
        }
        dir
    };
    let (a, b) = (make("a"), make("b"));
    let o = rigel(v(&[
        "run",
        a.to_str().unwrap(),
        b.to_str().unwrap(),
        "--parallel",
        "2",
        "--no-interactive",
        "--json",
    ]))
    .await;
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let e = envelope(&o);
    let cols = e["data"]["collections"].as_array().unwrap();
    assert_eq!(cols.len(), 2);
    assert_eq!(cols[0]["results"].as_array().unwrap().len(), 4);

    // Shards of one collection cover each request exactly once.
    let mut seen = Vec::new();
    for i in 1..=3 {
        let o = rigel(v(&[
            "run",
            a.to_str().unwrap(),
            "--shard",
            &format!("{i}/3"),
            "--no-interactive",
            "--json",
        ]))
        .await;
        assert_eq!(code(&o), 0);
        for r in envelope(&o)["data"]["results"].as_array().unwrap() {
            seen.push(r["path"].as_str().unwrap().to_owned());
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            "f/r1.req.toml",
            "f/r2.req.toml",
            "f/r3.req.toml",
            "f/r4.req.toml"
        ]
    );

    let o = rigel(v(&["run", a.to_str().unwrap(), "--shard", "4/3", "--json"])).await;
    assert_eq!(code(&o), 2);
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
