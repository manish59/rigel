//! Test core: hooks, `pm.eventually`, fixtures, seeded data, run ids, retries
//! and quarantine, against a local mock server.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rigel_engine::{HookKind, RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_folder_meta, save_request};
use rigel_model::{
    Auth, Collection, CollectionMeta, FolderMeta, Request, RetryPolicy, Script, ScriptLang, Scripts,
};
use rigel_script::{Limits, TestStatus};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn meta(scripts: Scripts) -> CollectionMeta {
    CollectionMeta {
        git: Default::default(),
        network: Default::default(),
        name: "Core".into(),
        format: 1,
        description: None,
        variables: vec![],
        auth: Auth::None,
        scripts,
    }
}

/// Write a collection: `root` requests plus `(folder, scripts, requests)`.
fn build(
    dir: &Path,
    root_scripts: Scripts,
    root: Vec<Request>,
    folders: Vec<(&str, Scripts, Vec<Request>)>,
) -> Collection {
    save_collection_meta(dir, &meta(root_scripts)).unwrap();
    for (i, mut r) in root.into_iter().enumerate() {
        r.seq = i as u32 + 1;
        save_request(&dir.join(format!("r{i}.req.toml")), &r).unwrap();
    }
    for (fi, (name, scripts, reqs)) in folders.into_iter().enumerate() {
        save_folder_meta(
            &dir.join(name),
            &FolderMeta {
                name: Some(name.into()),
                seq: 10 + fi as u32,
                scripts,
                ..Default::default()
            },
        )
        .unwrap();
        for (i, mut r) in reqs.into_iter().enumerate() {
            r.seq = i as u32 + 1;
            save_request(&dir.join(format!("{name}/r{i}.req.toml")), &r).unwrap();
        }
    }
    rigel_model::fs::load_collection(dir).unwrap()
}

/// A request that appends `label` to the collection variable `log`.
fn logging(name: &str, url: &str, label: &str, tests: &str) -> Request {
    let mut r = Request::new(name, "GET", url);
    r.scripts.pre_request = js(&append(label));
    r.scripts.tests = js(tests);
    r
}

fn append(label: &str) -> String {
    format!(
        "pm.collectionVariables.set('log', (pm.collectionVariables.get('log') || '') + '{label},');"
    )
}

fn opts(dir: &Path) -> RunOptions {
    RunOptions {
        base_dir: dir.to_path_buf(),
        ..Default::default()
    }
}

async fn ok_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;
    server
}

const PASS: &str = "pm.test('ok', () => pm.response.to.have.status(200));";

fn hook_scripts(label: &str) -> (Option<Script>, Option<Script>) {
    (
        js(&append(&format!("setup:{label}"))),
        js(&append(&format!("teardown:{label}"))),
    )
}

fn log_of(s: &rigel_engine::RunSummary) -> String {
    s.variables
        .collection
        .get("log")
        .cloned()
        .unwrap_or_default()
}

// ------------------------------------------------------------------ hooks

#[tokio::test]
async fn hooks_run_in_order() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (cs, ct) = hook_scripts("c");
    let (fs, ft) = hook_scripts("f");
    let url = server.uri();
    let collection = build(
        dir.path(),
        Scripts {
            setup: cs,
            teardown: ct,
            ..Default::default()
        },
        vec![logging("root", &url, "root", PASS)],
        vec![(
            "f",
            Scripts {
                setup: fs,
                teardown: ft,
                ..Default::default()
            },
            vec![logging("a", &url, "a", PASS), logging("b", &url, "b", PASS)],
        )],
    );
    let o = RunOptions {
        before_all: js(&append("before_all")),
        after_all: js(&append("after_all")),
        ..opts(dir.path())
    };
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    assert!(s.success(), "{:?}", s.hooks);
    assert_eq!(
        log_of(&s),
        "before_all,setup:c,root,setup:f,a,b,teardown:f,teardown:c,after_all,"
    );
    let kinds: Vec<_> = s.hooks.iter().map(|h| (h.kind, h.scope.as_str())).collect();
    assert_eq!(
        kinds,
        [
            (HookKind::BeforeAll, "run"),
            (HookKind::Setup, "collection"),
            (HookKind::Setup, "f"),
            (HookKind::Teardown, "f"),
            (HookKind::Teardown, "collection"),
            (HookKind::AfterAll, "run"),
        ]
    );
}

#[tokio::test]
async fn teardown_and_after_all_run_after_bail() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (_, ct) = hook_scripts("c");
    let (fs, ft) = hook_scripts("f");
    let url = server.uri();
    let collection = build(
        dir.path(),
        Scripts {
            teardown: ct,
            ..Default::default()
        },
        vec![],
        vec![(
            "f",
            Scripts {
                setup: fs,
                teardown: ft,
                ..Default::default()
            },
            vec![
                logging(
                    "bad",
                    &url,
                    "bad",
                    "pm.test('x', () => { throw new Error('boom'); });",
                ),
                logging("never", &url, "never", PASS),
            ],
        )],
    );
    let o = RunOptions {
        bail: true,
        after_all: js(&append("after_all")),
        ..opts(dir.path())
    };
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    assert_eq!(s.results.len(), 1);
    assert!(!s.success());
    assert_eq!(log_of(&s), "setup:f,bad,teardown:f,teardown:c,after_all,");
}

#[tokio::test]
async fn teardown_and_after_all_run_after_cancel() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (_, ct) = hook_scripts("c");
    let url = server.uri();
    let collection = build(
        dir.path(),
        Scripts {
            teardown: ct,
            ..Default::default()
        },
        vec![
            logging("one", &url, "one", PASS),
            logging("two", &url, "two", PASS),
        ],
        vec![],
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let o = RunOptions {
        cancel: Some(cancel.clone()),
        after_all: js(&append("after_all")),
        ..opts(dir.path())
    };
    let s = Runner::default()
        .run(&collection, &o, |_| cancel.store(true, Ordering::Relaxed))
        .await;
    assert!(s.cancelled);
    assert_eq!(s.results.len(), 1);
    assert_eq!(log_of(&s), "one,teardown:c,after_all,");
}

#[tokio::test]
async fn hook_failures_are_reported_separately() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let url = server.uri();
    let collection = build(
        dir.path(),
        Scripts {
            teardown: js("throw new Error('cleanup failed');"),
            ..Default::default()
        },
        vec![logging("r", &url, "r", PASS)],
        vec![],
    );
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    assert_eq!(s.stats.requests_failed, 0);
    assert_eq!(s.stats.hooks_failed, 1);
    assert!(!s.success());
    let h = &s.hooks[0];
    assert_eq!(h.kind, HookKind::Teardown);
    assert!(h.error.as_deref().unwrap().contains("cleanup failed"));
}

#[tokio::test]
async fn failed_folder_setup_skips_its_requests_but_still_tears_down() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let url = server.uri();
    let collection = build(
        dir.path(),
        Scripts::default(),
        vec![logging("root", &url, "root", PASS)],
        vec![(
            "f",
            Scripts {
                setup: js("throw new Error('no db');"),
                teardown: js(&append("teardown:f")),
                ..Default::default()
            },
            vec![logging("a", &url, "a", PASS)],
        )],
    );
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    assert_eq!(s.stats.requests_skipped, 1);
    assert!(s.results[1].skipped);
    assert_eq!(log_of(&s), "root,teardown:f,");
    assert_eq!(s.stats.hooks_failed, 1);
}

#[tokio::test]
async fn failed_before_all_runs_no_requests_but_after_all_runs() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let url = server.uri();
    let collection = build(
        dir.path(),
        Scripts::default(),
        vec![logging("r", &url, "r", PASS)],
        vec![],
    );
    let o = RunOptions {
        before_all: js("throw new Error('seed failed');"),
        after_all: js(&append("after_all")),
        ..opts(dir.path())
    };
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    assert!(s.results.is_empty());
    assert_eq!(log_of(&s), "after_all,");
    assert!(!s.success());
}

// ------------------------------------------------------------- eventually

fn eventually_collection(dir: &Path, url: &str, code: &str) -> Collection {
    let mut r = Request::new("poll", "GET", url);
    r.scripts.tests = js(code);
    build(dir, Scripts::default(), vec![r], vec![])
}

#[tokio::test]
async fn eventually_passes_once_the_condition_holds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/job"))
        .respond_with(ResponseTemplate::new(202))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job"))
        .respond_with(ResponseTemplate::new(200))
        .with_priority(2)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("{}/job", server.uri());
    let collection = eventually_collection(
        dir.path(),
        &url,
        &format!(
            "pm.test('job completes', async () => {{
                await pm.eventually(async (n) => {{
                    const r = await pm.sendRequest('{url}');
                    pm.expect(r.code).to.equal(200);
                    pm.variables.set('attempts', n);
                }}, {{ timeout: 3000, interval: 10 }});
            }});"
        ),
    );
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    let t = &s.results[0].tests[0];
    assert_eq!(t.status, TestStatus::Passed, "{t:?}");
    assert_eq!(
        s.variables.local.get("attempts").map(String::as_str),
        Some("2")
    );
}

#[tokio::test]
async fn eventually_times_out_with_last_error_and_attempts() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let collection = eventually_collection(
        dir.path(),
        &server.uri(),
        "pm.test('never', async () => {
            await pm.eventually(() => { pm.expect(1).to.equal(2); }, { timeout: 150, interval: 20 });
        });",
    );
    let started = Instant::now();
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    assert!(started.elapsed() < Duration::from_secs(3));
    let t = &s.results[0].tests[0];
    assert_eq!(t.status, TestStatus::Failed);
    let msg = t.error.as_deref().unwrap();
    assert!(msg.contains("gave up after"), "{msg}");
    assert!(msg.contains("attempts"), "{msg}");
    assert!(msg.contains("Last error"), "{msg}");
    assert!(msg.contains("expected 1 to equal 2"), "{msg}");
}

#[tokio::test]
async fn unawaited_eventually_failure_is_still_reported() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let collection = eventually_collection(
        dir.path(),
        &server.uri(),
        "pm.eventually(() => { throw new Error('nope'); }, { timeout: 50, interval: 10 });",
    );
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    let t = &s.results[0].tests[0];
    assert_eq!(t.name, "pm.eventually");
    assert_eq!(t.status, TestStatus::Failed);
    assert!(t.error.as_deref().unwrap().contains("nope"));
}

#[tokio::test]
async fn eventually_respects_the_script_time_limit() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let collection = eventually_collection(
        dir.path(),
        &server.uri(),
        "pm.test('t', async () => {
            await pm.eventually(() => { throw new Error('x'); }, { timeout: 60000, interval: 20 });
        });",
    );
    let o = RunOptions {
        script_limits: Limits {
            timeout: Duration::from_millis(600),
            ..Default::default()
        },
        ..opts(dir.path())
    };
    let started = Instant::now();
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    assert!(started.elapsed() < Duration::from_secs(3));
    let r = &s.results[0];
    assert!(r.error.is_none(), "{:?}", r.error);
    assert!(r.tests[0].error.as_deref().unwrap().contains("gave up"));
}

#[tokio::test]
async fn eventually_stops_when_the_run_is_cancelled() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    let collection = eventually_collection(
        dir.path(),
        &server.uri(),
        "pm.test('t', async () => {
            await pm.eventually(() => { throw new Error('x'); }, { timeout: 20000, interval: 30 });
        });",
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let o = RunOptions {
        cancel: Some(cancel.clone()),
        script_limits: Limits {
            timeout: Duration::from_secs(30),
            ..Default::default()
        },
        ..opts(dir.path())
    };
    let flag = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        flag.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    let msg = s.results[0].tests[0].error.as_deref().unwrap().to_owned();
    assert!(msg.contains("cancelled"), "{msg}");
}

// --------------------------------------------------------------- fixtures

#[tokio::test]
async fn fixtures_load_from_files_and_run_data() {
    let server = ok_server().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("fixtures")).unwrap();
    std::fs::write(
        dir.path().join("fixtures/users.json"),
        r#"[{"name": "Ada"}, {"name": "Grace"}]"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fixtures/plans.csv"),
        "id,price\nfree,0\npro,9\n",
    )
    .unwrap();
    let collection = eventually_collection(
        dir.path(),
        &server.uri(),
        "pm.test('fixtures', () => {
            pm.expect(pm.fixtures.get('users')[1].name).to.equal('Grace');
            pm.expect(pm.fixtures.get('plans')[1].price).to.equal('9');
            pm.expect(pm.fixtures.get('tenant').id).to.equal('t-1');
            pm.expect(pm.fixtures.list()).to.eql(['plans', 'tenant', 'users']);
            pm.expect(() => pm.fixtures.get('../etc/passwd')).to.throw();
            pm.expect(() => pm.fixtures.get('missing')).to.throw(/not found/);
        });",
    );
    let o = RunOptions {
        fixture_data: [("tenant".to_owned(), serde_json::json!({"id": "t-1"}))].into(),
        ..opts(dir.path())
    };
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    let t = &s.results[0].tests[0];
    assert_eq!(t.status, TestStatus::Passed, "{t:?}");
}

// ------------------------------------------------------------- seed / ids

async fn seeded_urls(seed: Option<u64>, server: &MockServer, dir: &Path) -> (String, Vec<String>) {
    server.reset().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
    let mut r = Request::new(
        "gen",
        "GET",
        format!(
            "{}/{{{{$randomInt}}}}/{{{{ random.digits(8) }}}}/{{{{$guid}}}}/{{{{ faker.email() }}}}",
            server.uri()
        ),
    );
    r.scripts.pre_request = js(
        "pm.request.headers.add({ key: 'X-Fake', value: pm.faker.email() + '|' + pm.faker.int(1, 1000000) + '|' + pm.faker.uuid() });",
    );
    let collection = build(dir, Scripts::default(), vec![r], vec![]);
    let o = RunOptions { seed, ..opts(dir) };
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    let reqs = server.received_requests().await.unwrap();
    let seen = reqs
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r.url.path(),
                r.headers.get("x-fake").unwrap().to_str().unwrap()
            )
        })
        .collect();
    (format!("{}", s.seed), seen)
}

#[tokio::test]
async fn seed_makes_generated_data_reproducible() {
    let server = MockServer::start().await;
    let (d1, d2, d3) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (seed_a, a) = seeded_urls(Some(42), &server, d1.path()).await;
    let (seed_b, b) = seeded_urls(Some(42), &server, d2.path()).await;
    let (_, c) = seeded_urls(Some(43), &server, d3.path()).await;
    assert_eq!(seed_a, "42");
    assert_eq!(seed_b, "42");
    assert_eq!(a, b);
    assert_ne!(a, c);
    // Unseeded runs pick a seed and report it; rerunning with it reproduces.
    let d4 = tempfile::tempdir().unwrap();
    let d5 = tempfile::tempdir().unwrap();
    let (picked, first) = seeded_urls(None, &server, d4.path()).await;
    let (_, again) = seeded_urls(Some(picked.parse().unwrap()), &server, d5.path()).await;
    assert_eq!(first, again);
}

#[tokio::test]
async fn run_ids_are_short_unique_and_visible_everywhere() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let mut r = Request::new("id", "GET", format!("{}/{{{{$runId}}}}", server.uri()));
    r.scripts.pre_request = js(
        "pm.variables.set('script_id', pm.run.id); pm.variables.set('mail', pm.run.email('alice'));",
    );
    let collection = build(dir.path(), Scripts::default(), vec![r], vec![]);
    let mut ids = std::collections::HashSet::new();
    for _ in 0..20 {
        let s = Runner::default()
            .run(&collection, &opts(dir.path()), |_| {})
            .await;
        assert_eq!(s.run_id.len(), 8);
        assert_eq!(s.results[0].url, format!("{}/{}", server.uri(), s.run_id));
        assert_eq!(s.variables.local["script_id"], s.run_id);
        assert_eq!(
            s.variables.local["mail"],
            format!("run-{}+alice@test.local", s.run_id)
        );
        assert!(ids.insert(s.run_id));
    }
    let paths: Vec<String> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| r.url.path().trim_start_matches('/').to_owned())
        .collect();
    assert_eq!(
        paths.iter().collect::<std::collections::HashSet<_>>().len(),
        20
    );
    assert!(paths.iter().all(|p| p.len() == 8));
}

// ------------------------------------------------------- retries / flaky

async fn flaky_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(ResponseTemplate::new(200))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/down"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn retries_report_attempts_and_flaky() {
    let server = flaky_server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut r = Request::new("flaky", "GET", format!("{}/flaky", server.uri()));
    r.scripts.tests = js(PASS);
    r.scripts.retry = Some(RetryPolicy {
        retries: 3,
        delay_ms: Some(5),
    });
    let collection = build(dir.path(), Scripts::default(), vec![r], vec![]);
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    let r = &s.results[0];
    assert_eq!(r.attempts, 3);
    assert!(r.flaky);
    assert!(s.success());
    assert_eq!(s.stats.requests_flaky, 1);
    assert_eq!(s.stats.tests_passed, 1);
    assert_eq!(s.stats.tests_failed, 0, "only the final attempt is counted");
}

#[tokio::test]
async fn retry_policy_inherits_from_folder_and_cli_default() {
    let server = flaky_server().await;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("{}/flaky", server.uri());
    let collection = build(
        dir.path(),
        Scripts::default(),
        vec![],
        vec![(
            "f",
            Scripts {
                retry: Some(RetryPolicy {
                    retries: 2,
                    delay_ms: None,
                }),
                ..Default::default()
            },
            vec![logging("in-folder", &url, "x", PASS)],
        )],
    );
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    assert_eq!(s.results[0].attempts, 3);
    assert!(s.success());

    // The run-level default applies to requests with no policy.
    let server = flaky_server().await;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("{}/flaky", server.uri());
    let collection = build(
        dir.path(),
        Scripts::default(),
        vec![logging("plain", &url, "x", PASS)],
        vec![],
    );
    let o = RunOptions {
        retries: Some(2),
        retry_delay: Some(Duration::from_millis(1)),
        ..opts(dir.path())
    };
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    assert_eq!(s.results[0].attempts, 3);
    assert!(s.success());

    // Without any policy a failure is final (fresh server: counters reset).
    let server = flaky_server().await;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("{}/flaky", server.uri());
    let collection = build(
        dir.path(),
        Scripts::default(),
        vec![logging("plain", &url, "x", PASS)],
        vec![],
    );
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    assert_eq!(s.results[0].attempts, 1);
    assert!(!s.success());
}

#[tokio::test]
async fn exhausted_retries_still_fail() {
    let server = flaky_server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut r = logging("down", &format!("{}/down", server.uri()), "x", PASS);
    r.scripts.retry = Some(RetryPolicy {
        retries: 2,
        delay_ms: None,
    });
    let collection = build(dir.path(), Scripts::default(), vec![r], vec![]);
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    assert_eq!(s.results[0].attempts, 3);
    assert!(!s.results[0].flaky);
    assert!(!s.success());
}

#[tokio::test]
async fn quarantined_failures_are_reported_but_do_not_fail_the_run() {
    let server = flaky_server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut q = logging("quarantined", &format!("{}/down", server.uri()), "q", PASS);
    q.scripts.tags = vec!["quarantine".into()];
    let collection = build(
        dir.path(),
        Scripts::default(),
        vec![
            q,
            logging("ok", &format!("{}/flaky", server.uri()), "ok", ""),
        ],
        vec![],
    );
    // A third request after a quarantined failure still runs under --bail.
    let o = RunOptions {
        bail: true,
        ..opts(dir.path())
    };
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    assert!(s.success());
    assert_eq!(s.results.len(), 2);
    assert!(s.results[0].quarantined);
    assert_eq!(s.stats.requests_quarantined, 1);
    assert_eq!(s.stats.tests_failed, 0);

    // --no-quarantine: it counts.
    let o = RunOptions {
        quarantine: false,
        ..opts(dir.path())
    };
    let s = Runner::default().run(&collection, &o, |_| {}).await;
    assert!(!s.success());
    assert!(!s.results[0].quarantined);
    assert_eq!(s.stats.tests_failed, 1);
}

#[tokio::test]
async fn quarantine_tag_on_a_folder_covers_its_requests() {
    let server = flaky_server().await;
    let dir = tempfile::tempdir().unwrap();
    let collection = build(
        dir.path(),
        Scripts::default(),
        vec![],
        vec![(
            "wobbly",
            Scripts {
                tags: vec!["quarantine".into()],
                ..Default::default()
            },
            vec![logging("d", &format!("{}/down", server.uri()), "d", PASS)],
        )],
    );
    let s = Runner::default()
        .run(&collection, &opts(dir.path()), |_| {})
        .await;
    assert!(s.success());
    assert!(s.results[0].quarantined);
}

// ---------------------------------------------------- model compatibility

#[test]
fn new_model_fields_round_trip_and_stay_out_of_old_files() {
    let plain = Scripts::default();
    assert!(plain.is_empty());
    assert_eq!(serde_json::to_string(&plain).unwrap(), "{}");
    let s = Scripts {
        setup: js("1"),
        retry: Some(RetryPolicy {
            retries: 2,
            delay_ms: Some(10),
        }),
        tags: vec!["quarantine".into()],
        ..Default::default()
    };
    let text = serde_json::to_string(&s).unwrap();
    assert_eq!(serde_json::from_str::<Scripts>(&text).unwrap(), s);
    assert!(s.quarantined());
}
