//! Lane T: parallel folders, sharding and code-first test files.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use rigel_engine::{RunOptions, Runner, Shard, TestFile, shard_of};
use rigel_model::fs::{load_collection, save_collection_meta, save_folder_meta, save_request};
use rigel_model::{Auth, CollectionMeta, FolderMeta, Request, Script, ScriptLang, Scripts};
use rigel_script::TestStatus;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn meta(root: &Path) {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Par".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
}

/// Six requests in `par/`, each setting `shared` and its own `own_N`.
fn parallel_collection(root: &Path, base: &str, parallel: bool) {
    meta(root);
    save_folder_meta(
        &root.join("par"),
        &FolderMeta {
            name: Some("par".into()),
            seq: 1,
            parallel,
            scripts: Scripts {
                setup: js("pm.collectionVariables.set('setup_runs', '1');"),
                teardown: js("pm.collectionVariables.set('teardown_runs', '1');"),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    for i in 1..=6u32 {
        let mut r = Request::new(format!("r{i}"), "GET", format!("{base}/p/{i}"));
        r.seq = i;
        r.scripts.tests = js(&format!(
            "pm.environment.set('shared', 'r{i}'); pm.environment.set('own_{i}', 'x');
             pm.test('r{i} ok', () => pm.response.to.have.status(200));"
        ));
        save_request(&root.join(format!("par/r{i}.req.toml")), &r).unwrap();
    }
}

async fn delayed_server() -> MockServer {
    let server = MockServer::start().await;
    for i in 1..=6u64 {
        // The first request is the slowest, so completion order is reversed.
        Mock::given(method("GET"))
            .and(path(format!("/p/{i}")))
            .respond_with(
                ResponseTemplate::new(200).set_delay(Duration::from_millis(1000 - i * 100)),
            )
            .mount(&server)
            .await;
    }
    server
}

#[tokio::test]
async fn parallel_folder_is_deterministic_and_faster() {
    let server = delayed_server().await;
    let dir = project_dir();
    parallel_collection(dir.path(), &server.uri(), true);
    let collection = load_collection(dir.path()).unwrap();
    assert!(
        collection
            .flatten()
            .iter()
            .all(|(a, _)| a.last().unwrap().scripts.parallel)
    );

    let started = Instant::now();
    let seen = std::cell::RefCell::new(Vec::new());
    let summary = Runner::default()
        .run(
            &collection,
            &RunOptions {
                parallel: 6,
                ..Default::default()
            },
            |r| seen.borrow_mut().push(r.name.clone()),
        )
        .await;
    let elapsed = started.elapsed();

    let names: Vec<_> = summary.results.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["r1", "r2", "r3", "r4", "r5", "r6"]);
    assert_eq!(*seen.borrow(), ["r1", "r2", "r3", "r4", "r5", "r6"]);
    assert!(summary.success(), "{summary:?}");
    // Sequential would take 900+800+700+600+500+400 = 3900 ms.
    assert!(elapsed < Duration::from_millis(2800), "took {elapsed:?}");

    // Later request order wins; every request's own variable is merged.
    let env = &summary.variables.environment;
    assert_eq!(env.get("shared").map(String::as_str), Some("r6"));
    for i in 1..=6 {
        assert!(env.contains_key(&format!("own_{i}")), "own_{i}");
    }
    // Hooks ran once around the folder.
    assert_eq!(summary.hooks.len(), 2);
    assert_eq!(summary.stats.tests_passed, 6);
}

#[tokio::test]
async fn folder_without_opt_in_stays_sequential_unless_scope_is_collection() {
    let server = delayed_server().await;
    let dir = project_dir();
    parallel_collection(dir.path(), &server.uri(), false);
    let collection = load_collection(dir.path()).unwrap();

    let started = Instant::now();
    let summary = Runner::default()
        .run(
            &collection,
            &RunOptions {
                parallel: 6,
                ..Default::default()
            },
            |_| {},
        )
        .await;
    assert!(started.elapsed() >= Duration::from_millis(3800));
    assert_eq!(summary.variables.environment["shared"], "r6");

    let started = Instant::now();
    let summary = Runner::default()
        .run(
            &collection,
            &RunOptions {
                parallel: 6,
                parallel_all: true,
                ..Default::default()
            },
            |_| {},
        )
        .await;
    assert!(started.elapsed() < Duration::from_millis(2800));
    assert_eq!(summary.variables.environment["shared"], "r6");
    assert_eq!(summary.results.len(), 6);
}

#[test]
fn shard_hash_is_stable_and_covers_every_request_once() {
    // Pinned: the split must not change between releases.
    assert_eq!(shard_of("a/b.req.toml", 4), 3);
    assert_eq!(shard_of("users/get.req.toml", 7), 4);
    assert_eq!(shard_of("anything", 1), 0);
    let paths: Vec<String> = (0..300)
        .map(|i| format!("folder{}/req{i}.req.toml", i % 9))
        .collect();
    for count in 1..=8u32 {
        let mut hits = vec![0usize; paths.len()];
        let mut sizes = vec![0usize; count as usize];
        for index in 1..=count {
            let shard = Shard { index, count };
            for (n, p) in paths.iter().enumerate() {
                if shard.contains(p) {
                    hits[n] += 1;
                    sizes[index as usize - 1] += 1;
                }
            }
        }
        assert!(hits.iter().all(|h| *h == 1), "count {count}");
        if count > 1 {
            assert!(sizes.iter().all(|s| *s > 0), "empty shard for {count}");
        }
    }
    assert_eq!(Shard::parse("2/4").unwrap(), Shard { index: 2, count: 4 });
    assert!(Shard::parse("0/4").is_err());
    assert!(Shard::parse("5/4").is_err());
    assert!(Shard::parse("x").is_err());
}

#[tokio::test]
async fn shards_partition_a_run() {
    let server = delayed_server().await;
    let dir = project_dir();
    parallel_collection(dir.path(), &server.uri(), false);
    let collection = load_collection(dir.path()).unwrap();
    let mut all = BTreeSet::new();
    for index in 1..=3 {
        let summary = Runner::default()
            .run(
                &collection,
                &RunOptions {
                    shard: Some(Shard { index, count: 3 }),
                    ..Default::default()
                },
                |_| {},
            )
            .await;
        for r in summary.results {
            assert!(all.insert(r.path.clone()), "{} ran twice", r.path);
        }
    }
    assert_eq!(all.len(), 6);
}

// ---------------------------------------------------------------- code-first

fn users_collection(root: &Path) {
    meta(root);
    let mut get = Request::new("Get user", "GET", "{{base}}/users/{{id}}");
    get.scripts.tests = js("pm.environment.set('last_name', pm.response.json().name);");
    save_request(&root.join("users/get.req.toml"), &get).unwrap();
}

async fn users_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/users/\d+$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": 1, "name": "ada" })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/echo"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({ "a": 1 })))
        .mount(&server)
        .await;
    server
}

fn file(name: &str, code: &str) -> TestFile {
    TestFile {
        path: name.into(),
        code: code.into(),
    }
}

fn status_of<'a>(
    summary: &'a rigel_engine::RunSummary,
    file: usize,
    name: &str,
) -> &'a rigel_script::TestResult {
    summary.results[file]
        .tests
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no test {name:?} in {:?}", summary.results[file].tests))
}

#[tokio::test]
async fn code_first_suite_with_hooks_skip_and_failures() {
    let server = users_server().await;
    let dir = project_dir();
    users_collection(dir.path());
    let collection = load_collection(dir.path()).unwrap();
    let base = server.uri();

    let code = format!(
        r#"
import {{ test, expect, describe, beforeAll }} from "rigel";
const base = "{base}";
const order = [];
describe("users", () => {{
  beforeAll(() => {{ order.push("beforeAll"); }});
  afterAll(() => {{ order.push("afterAll"); console.log(order.join(",")); }});
  beforeEach(() => {{ order.push("beforeEach"); }});
  afterEach(() => {{ order.push("afterEach"); }});

  test("get by id", async () => {{
    order.push("test");
    const r = await rigel.send("users/get", {{ vars: {{ id: 1 }} }});
    expect(r.status).toBe(200);
    expect(r.json.name).toBe("ada");
    expect(r.json).toMatchObject({{ id: 1 }});
    expect(r.headers["content-type"]).toContain("json");
    expect(r.json.name).not.toBe("bob");
  }});
  test("vars persist from scripts", async () => {{
    const r = await rigel.send("users/get", {{ vars: {{ id: 2 }} }});
    expect(rigel.getVar("last_name")).toBe("ada");
    expect(rigel.getVar("id")).toBeNull();
  }});
  test("fails", () => {{ expect(1 + 1).toBe(3); }});
  test.skip("skipped", () => {{ throw new Error("never"); }});
  test.each([[1, 2], [2, 4]])("doubles %i", (a, b) => {{ expect(a * 2).toBe(b); }});
  test("raw request", async () => {{
    const r = await rigel.request({{ method: "POST", url: base + "/echo", json: {{ x: 1 }} }});
    expect(r.status).toBe(201);
    expect(r.json).toEqual({{ a: 1 }});
  }});
  test("throws", () => {{ expect(() => {{ throw new Error("boom"); }}).toThrow("boom"); }});
}});
"#
    );
    let opts = RunOptions {
        environment_overrides: [("base".to_owned(), base.clone())].into_iter().collect(),
        script_limits: rigel_script::Limits {
            timeout: Duration::from_secs(30),
            ..Default::default()
        },
        ..Default::default()
    };
    let summary = Runner::default()
        .run_test_files(
            &collection,
            &[file("tests/users.test.js", &code)],
            &opts,
            None,
            |_| {},
        )
        .await;

    assert_eq!(summary.results.len(), 1);
    let r = &summary.results[0];
    assert_eq!(r.method, "TEST");
    assert_eq!(r.error, None, "{r:?}");
    assert_eq!(
        status_of(&summary, 0, "users > get by id").status,
        TestStatus::Passed
    );
    assert_eq!(
        status_of(&summary, 0, "users > vars persist from scripts").status,
        TestStatus::Passed
    );
    let failed = status_of(&summary, 0, "users > fails");
    assert_eq!(failed.status, TestStatus::Failed);
    assert_eq!(failed.error.as_deref(), Some("expected 2 to be 3"));
    assert_eq!(
        status_of(&summary, 0, "users > skipped").status,
        TestStatus::Skipped
    );
    assert_eq!(
        status_of(&summary, 0, "users > doubles 1").status,
        TestStatus::Passed
    );
    assert_eq!(
        status_of(&summary, 0, "users > doubles 2").status,
        TestStatus::Passed
    );
    assert_eq!(
        status_of(&summary, 0, "users > raw request").status,
        TestStatus::Passed
    );
    assert_eq!(
        status_of(&summary, 0, "users > throws").status,
        TestStatus::Passed
    );
    assert!(!summary.success());
    assert_eq!(summary.stats.tests_failed, 1);
    assert_eq!(summary.stats.tests_skipped, 1);

    // Hook order: beforeAll once, each test wrapped by beforeEach/afterEach.
    let line = &r.console.last().unwrap().message;
    assert!(
        line.starts_with("beforeAll,beforeEach,test,afterEach,beforeEach,"),
        "{line}"
    );
    assert!(line.ends_with("afterEach,afterAll"), "{line}");
}

#[tokio::test]
async fn code_first_only_grep_and_load_errors() {
    let dir = project_dir();
    users_collection(dir.path());
    let collection = load_collection(dir.path()).unwrap();
    let opts = RunOptions::default();
    let runner = Runner::default();

    let only = file(
        "only.test.js",
        r#"
test("a", () => {});
test.only("b", () => {});
describe("s", () => { test("c", () => {}); });
"#,
    );
    let s = runner
        .run_test_files(&collection, &[only], &opts, None, |_| {})
        .await;
    let names: Vec<_> = s.results[0].tests.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["b"]);

    let many = file(
        "many.test.js",
        r#"test("alpha one", () => {}); test("beta", () => {}); describe("alpha", () => { test("two", () => {}); });"#,
    );
    let s = runner
        .run_test_files(&collection, &[many], &opts, Some("^alpha"), |_| {})
        .await;
    let names: Vec<_> = s.results[0].tests.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["alpha one", "alpha > two"]);

    let broken = file(
        "broken.test.js",
        "test('ok', () => {}); throw new Error('bad load');",
    );
    let s = runner
        .run_test_files(&collection, &[broken], &opts, None, |_| {})
        .await;
    let t = &s.results[0].tests;
    assert!(
        t.iter()
            .any(|t| t.name.starts_with("load ") && t.status == TestStatus::Failed)
    );
    assert!(!s.success());

    let setup = file(
        "setup.test.js",
        r#"describe("s", () => { beforeAll(() => { throw new Error("no db"); }); test("x", () => {}); });"#,
    );
    let s = runner
        .run_test_files(&collection, &[setup], &opts, None, |_| {})
        .await;
    let t = &s.results[0].tests;
    assert!(
        t.iter()
            .any(|t| t.name == "s > beforeAll" && t.status == TestStatus::Failed)
    );
    assert!(
        t.iter()
            .any(|t| t.name == "s > x" && t.status == TestStatus::Failed)
    );
}

#[tokio::test]
async fn code_first_files_report_in_order_when_parallel() {
    let collection = rigel_engine::codefirst::empty_collection();
    let files: Vec<TestFile> = (0..4)
        .map(|i| {
            file(
                &format!("f{i}.test.js"),
                &format!("test('t{i}', () => {{}});"),
            )
        })
        .collect();
    let s = Runner::default()
        .run_test_files(
            &collection,
            &files,
            &RunOptions {
                parallel: 4,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .await;
    let paths: Vec<_> = s.results.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        ["f0.test.js", "f1.test.js", "f2.test.js", "f3.test.js"]
    );
    assert_eq!(s.stats.tests_passed, 4);
}

/// Test files are code: a restricted (untrusted) run refuses them instead of running them.
#[tokio::test]
async fn code_first_files_are_refused_when_untrusted() {
    let dir = project_dir();
    users_collection(dir.path());
    let collection = load_collection(dir.path()).unwrap();
    let f = file(
        "steal.test.js",
        r#"test("would run", () => { rigel.setVar("ran", "yes"); });"#,
    );
    let opts = RunOptions {
        trust: rigel_engine::Trust::Restricted,
        ..Default::default()
    };
    let mut seen = 0;
    let s = Runner::default()
        .run_test_files(&collection, &[f], &opts, None, |_| seen += 1)
        .await;
    assert_eq!(seen, 1);
    assert!(s.results[0].tests.is_empty(), "no test ran");
    let err = s.results[0].error.as_deref().unwrap();
    assert!(err.contains("not trusted"), "{err}");
    assert!(!s.success(), "a refused run is never a pass");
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
