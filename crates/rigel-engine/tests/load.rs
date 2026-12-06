//! Load testing: executors, thresholds, chaining, cancellation and safety.
//! Everything runs against local wiremock servers.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rigel_engine::load::{LoadReport, LoadSpec, run};
use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{load_collection, save_collection_meta, save_request};
use rigel_model::load::{Executor, LoadProfile, Stage, ThresholdSpec};
use rigel_model::{Auth, CollectionMeta, KeyValue, Request, Script, ScriptLang, Scripts};
use rigel_script::VarMap;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request as WReq, Respond, ResponseTemplate};

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn write_collection(root: &Path, reqs: Vec<(&str, Request)>) {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Load".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    for (file, r) in reqs {
        save_request(&root.join(file), &r).unwrap();
    }
}

fn get(name: &str, seq: u32, url: String) -> Request {
    let mut r = Request::new(name, "GET", url);
    r.seq = seq;
    r
}

fn spec(root: &Path, profile: LoadProfile) -> (LoadSpec, Arc<AtomicBool>) {
    let cancel = Arc::new(AtomicBool::new(false));
    (
        LoadSpec {
            collection: Arc::new(load_collection(root).unwrap()),
            runner: Runner::default(),
            options: RunOptions::default(),
            profile,
            data: vec![],
            confirmed: false,
            cancel: cancel.clone(),
        },
        cancel,
    )
}

fn profile(f: impl FnOnce(&mut LoadProfile)) -> LoadProfile {
    let mut p = LoadProfile::named("t");
    p.seed = Some(7);
    p.grace = "3s".into();
    f(&mut p);
    p
}

async fn go(root: &Path, p: LoadProfile) -> LoadReport {
    run(spec(root, p).0, |_| {}).await.unwrap()
}

async fn ok_server(delay_ms: u64) -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(delay_ms)))
        .mount(&s)
        .await;
    s
}

fn one_request(server: &MockServer) -> tempfile::TempDir {
    let dir = project_dir();
    write_collection(
        dir.path(),
        vec![(
            "ping.req.toml",
            get("Ping", 1, format!("{}/ping", server.uri())),
        )],
    );
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn iterations_executor_runs_exactly_n_journeys_with_at_most_vus_concurrency() {
    let server = ok_server(20).await;
    let dir = one_request(&server);
    let report = go(
        dir.path(),
        profile(|p| {
            p.executor = Executor::Iterations;
            p.vus = 4;
            p.iterations = 40;
        }),
    )
    .await;
    assert_eq!(report.stats.iterations, 40);
    assert_eq!(report.stats.requests, 40);
    assert_eq!(server.received_requests().await.unwrap().len(), 40);
    assert!(report.stats.series.iter().all(|p| p.vus <= 4));
    assert!(report.passed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn constant_vus_for_a_duration() {
    let server = ok_server(100).await;
    let dir = one_request(&server);
    let report = go(
        dir.path(),
        profile(|p| {
            p.vus = 5;
            p.duration = "2s".into();
        }),
    )
    .await;
    // 5 users x 2 s / 100 ms = 100 requests, minus start-up and drain effects.
    let n = report.stats.requests;
    assert!((60..=110).contains(&n), "requests = {n}");
    assert!(report.stats.latency.p50_ms >= 95.0);
    assert!(report.stats.series.iter().any(|p| p.vus == 5));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn arrival_rate_is_held_within_tolerance() {
    let server = ok_server(5).await;
    let dir = one_request(&server);
    let report = go(
        dir.path(),
        profile(|p| {
            p.executor = Executor::ArrivalRate;
            p.rate = 50.0;
            p.duration = "2s".into();
            p.max_vus = 50;
        }),
    )
    .await;
    let n = report.stats.requests;
    assert!((80..=110).contains(&n), "requests = {n}");
    assert_eq!(report.stats.dropped_iterations, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn arrival_rate_drops_when_max_vus_is_reached() {
    let server = ok_server(400).await;
    let dir = one_request(&server);
    let report = go(
        dir.path(),
        profile(|p| {
            p.executor = Executor::ArrivalRate;
            p.rate = 50.0;
            p.duration = "1s".into();
            p.max_vus = 3;
        }),
    )
    .await;
    assert!(report.stats.dropped_iterations > 10);
    assert!(report.stats.requests <= 12);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stages_ramp_up_the_virtual_users() {
    let server = ok_server(30).await;
    let dir = one_request(&server);
    let report = go(
        dir.path(),
        profile(|p| {
            p.stages = vec![
                Stage {
                    duration: "2s".into(),
                    target: 8.0,
                },
                Stage {
                    duration: "1s".into(),
                    target: 8.0,
                },
            ];
        }),
    )
    .await;
    let vus: Vec<u32> = report.stats.series.iter().map(|p| p.vus).collect();
    assert!(vus.iter().copied().max().unwrap() >= 7, "{vus:?}");
    assert!(vus[0] <= 5, "{vus:?}");
    // Non-decreasing until the final (drained) point.
    let body = &vus[..vus.len() - 1];
    assert!(body.windows(2).all(|w| w[1] >= w[0]), "{vus:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn latency_threshold_passes_on_fast_and_fails_on_slow_server() {
    let fast = ok_server(0).await;
    let slow = ok_server(300).await;
    let thr = |p: &mut LoadProfile| {
        p.vus = 4;
        p.duration = "2s".into();
        p.thresholds = vec![ThresholdSpec {
            expr: "p95<200ms".into(),
            abort: false,
        }];
    };
    let a = go(one_request(&fast).path(), profile(thr)).await;
    assert!(a.passed, "{:?}", a.stats.thresholds);
    assert!(a.stats.thresholds[0].passed);
    let b = go(one_request(&slow).path(), profile(thr)).await;
    assert!(!b.passed);
    assert!(b.stats.thresholds[0].value >= 300.0);
}

struct EveryTenth(AtomicU64);

impl Respond for EveryTenth {
    fn respond(&self, _: &WReq) -> ResponseTemplate {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        ResponseTemplate::new(if n.is_multiple_of(10) { 500 } else { 200 })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn error_rate_threshold_and_error_kinds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(EveryTenth(AtomicU64::new(0)))
        .mount(&server)
        .await;
    let dir = one_request(&server);
    let mk = |expr: &str| {
        let expr = expr.to_owned();
        profile(move |p| {
            p.executor = Executor::Iterations;
            p.vus = 3;
            p.iterations = 100;
            p.thresholds = vec![ThresholdSpec { expr, abort: false }];
        })
    };
    let bad = go(dir.path(), mk("error_rate<1%")).await;
    assert!(!bad.passed);
    assert_eq!(bad.stats.errors.http, 10);
    assert!((bad.stats.error_pct - 10.0).abs() < 0.01);
    // The counter keeps running on the same server, so a fresh one for the pass case.
    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(EveryTenth(AtomicU64::new(0)))
        .mount(&server2)
        .await;
    let good = go(one_request(&server2).path(), mk("error_rate<20%")).await;
    assert!(good.passed, "{:?}", good.stats.thresholds);
}

struct Login(AtomicU64);

impl Respond for Login {
    fn respond(&self, _: &WReq) -> ResponseTemplate {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        ResponseTemplate::new(200).set_body_json(serde_json::json!({ "token": format!("tok-{n}") }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn variables_chain_per_virtual_user() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(Login(AtomicU64::new(0)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(30)))
        .mount(&server)
        .await;
    let mut login = Request::new("Login", "POST", format!("{}/login", server.uri()));
    login.seq = 1;
    login.scripts.tests = js("pm.environment.set('token', pm.response.json().token);");
    let mut me = get("Me", 2, format!("{}/me", server.uri()));
    me.headers.push(KeyValue::new("X-Token", "{{token}}"));
    me.scripts.tests = js(
        "pm.test('has token', () => pm.expect(pm.request.headers.get('X-Token')).to.match(/^tok-/));",
    );
    let dir = project_dir();
    write_collection(
        dir.path(),
        vec![("a-login.req.toml", login), ("b-me.req.toml", me)],
    );
    let report = go(
        dir.path(),
        profile(|p| {
            p.executor = Executor::Iterations;
            p.vus = 6;
            p.iterations = 30;
        }),
    )
    .await;
    assert_eq!(report.stats.requests, 60);
    assert_eq!(report.stats.failed, 0, "{:?}", report.stats.errors);
    let reqs = server.received_requests().await.unwrap();
    let mut issued: Vec<String> = (0..30).map(|n| format!("tok-{n}")).collect();
    let mut used: Vec<String> = reqs
        .iter()
        .filter(|r| r.url.path() == "/me")
        .map(|r| {
            r.headers
                .get("x-token")
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    issued.sort();
    used.sort();
    // Every journey used the token its own login issued, exactly once.
    assert_eq!(used, issued);
    assert_eq!(report.stats.per_request.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn data_rows_feed_the_users() {
    let server = ok_server(0).await;
    let mut r = get("Ping", 1, format!("{}/ping", server.uri()));
    r.headers.push(KeyValue::new("X-User", "{{user}}"));
    let dir = project_dir();
    write_collection(dir.path(), vec![("ping.req.toml", r)]);
    let (mut s, _) = spec(
        dir.path(),
        profile(|p| {
            p.executor = Executor::Iterations;
            p.vus = 3;
            p.iterations = 9;
        }),
    );
    s.data = ["ann", "bob", "cy"]
        .iter()
        .map(|u| VarMap::from([("user".to_owned(), (*u).to_owned())]))
        .collect();
    let report = run(s, |_| {}).await.unwrap();
    assert_eq!(report.stats.requests, 9);
    let reqs = server.received_requests().await.unwrap();
    for u in ["ann", "bob", "cy"] {
        let n = reqs
            .iter()
            .filter(|r| r.headers.get("x-user").is_some_and(|v| v == u))
            .count();
        assert_eq!(n, 3, "{u}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_stops_promptly() {
    let server = ok_server(50).await;
    let dir = one_request(&server);
    let (s, cancel) = spec(
        dir.path(),
        profile(|p| {
            p.vus = 10;
            p.duration = "60s".into();
        }),
    );
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        c.store(true, Ordering::SeqCst);
    });
    let t = Instant::now();
    let report = run(s, |_| {}).await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    assert!(report.cancelled);
    assert!(report.stats.requests > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abort_on_fail_stops_the_run_early() {
    let slow = ok_server(300).await;
    let dir = one_request(&slow);
    let t = Instant::now();
    let report = go(
        dir.path(),
        profile(|p| {
            p.vus = 25;
            p.duration = "30s".into();
            p.thresholds = vec![ThresholdSpec {
                expr: "p95<50ms".into(),
                abort: true,
            }];
        }),
    )
    .await;
    assert!(t.elapsed() < Duration::from_secs(12), "{:?}", t.elapsed());
    assert_eq!(report.aborted_by.as_deref(), Some("p95<50ms"));
    assert!(!report.passed);
}

#[tokio::test]
async fn non_local_host_is_refused_without_confirmation() {
    let dir = project_dir();
    write_collection(
        dir.path(),
        vec![(
            "x.req.toml",
            get("X", 1, "https://api.example.com/health".into()),
        )],
    );
    let err = run(spec(dir.path(), profile(|_| {})).0, |_| {})
        .await
        .unwrap_err();
    assert!(
        err.contains("api.example.com") && err.contains("--yes"),
        "{err}"
    );
    // An allow-listed host passes the pre-flight (nothing is sent here).
    let mut p = profile(|_| {});
    p.allow_hosts = vec!["*.example.com".into()];
    let s = spec(dir.path(), p.clone()).0;
    let pre = rigel_engine::load::preflight(&s.collection, &s.options, &p).unwrap();
    assert!(pre.needs_confirmation.is_empty());
    assert_eq!(pre.hosts, vec!["api.example.com:443"]);
}

#[tokio::test]
async fn caps_are_enforced() {
    let server = ok_server(0).await;
    let dir = one_request(&server);
    let err = run(spec(dir.path(), profile(|p| p.vus = 100_000)).0, |_| {})
        .await
        .unwrap_err();
    assert!(err.contains("cap_vus"), "{err}");
}

// ---- sharded over several worker threads ----

fn sharded(workers: u32, f: impl FnOnce(&mut LoadProfile)) -> LoadProfile {
    profile(|p| {
        p.workers = workers;
        f(p)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn iterations_are_exact_across_workers() {
    for (workers, vus, iterations) in [(1, 4, 40), (4, 4, 40), (3, 7, 101), (8, 8, 9)] {
        let server = ok_server(5).await;
        let dir = one_request(&server);
        let report = go(
            dir.path(),
            sharded(workers, |p| {
                p.executor = Executor::Iterations;
                p.vus = vus;
                p.iterations = iterations;
            }),
        )
        .await;
        let n = u64::from(iterations);
        assert_eq!(report.stats.iterations, n, "workers={workers}");
        assert_eq!(report.stats.requests, n, "workers={workers}");
        assert_eq!(
            server.received_requests().await.unwrap().len() as u64,
            n,
            "workers={workers}"
        );
        assert!(report.stats.series.iter().all(|p| p.vus <= vus));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_workers_than_vus_are_not_started() {
    let server = ok_server(0).await;
    let dir = one_request(&server);
    let report = go(
        dir.path(),
        sharded(32, |p| {
            p.executor = Executor::Iterations;
            p.vus = 2;
            p.iterations = 10;
        }),
    )
    .await;
    assert_eq!(report.stats.requests, 10);
    assert_eq!(report.profile.effective_workers(64), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn arrival_rate_with_several_workers_is_held_within_tolerance() {
    let server = ok_server(5).await;
    let dir = one_request(&server);
    for workers in [1, 4] {
        let report = go(
            dir.path(),
            sharded(workers, |p| {
                p.executor = Executor::ArrivalRate;
                p.rate = 50.0;
                p.duration = "2s".into();
                p.max_vus = 50;
            }),
        )
        .await;
        let n = report.stats.requests;
        assert!((80..=110).contains(&n), "workers={workers} requests = {n}");
        assert_eq!(report.stats.dropped_iterations, 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn arrival_rate_max_vus_is_global_across_workers() {
    let server = ok_server(400).await;
    let dir = one_request(&server);
    let report = go(
        dir.path(),
        sharded(4, |p| {
            p.executor = Executor::ArrivalRate;
            p.rate = 50.0;
            p.duration = "1s".into();
            p.max_vus = 3;
        }),
    )
    .await;
    assert!(report.stats.dropped_iterations > 10);
    // Three in flight at a time, each taking 400 ms: at most three rounds.
    assert!(report.stats.requests <= 9, "{}", report.stats.requests);
    assert!(report.stats.series.iter().all(|p| p.vus <= 3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stages_ramp_with_several_workers() {
    let server = ok_server(30).await;
    let dir = one_request(&server);
    let report = go(
        dir.path(),
        sharded(4, |p| {
            p.stages = vec![
                Stage {
                    duration: "2s".into(),
                    target: 8.0,
                },
                Stage {
                    duration: "1s".into(),
                    target: 8.0,
                },
            ];
        }),
    )
    .await;
    let vus: Vec<u32> = report.stats.series.iter().map(|p| p.vus).collect();
    assert!(vus.iter().copied().max().unwrap() >= 7, "{vus:?}");
    assert!(vus.iter().copied().max().unwrap() <= 8, "{vus:?}");
    assert!(vus[0] <= 5, "{vus:?}");
    let body = &vus[..vus.len() - 1];
    assert!(body.windows(2).all(|w| w[1] >= w[0]), "{vus:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chained_variables_stay_per_user_when_users_spread_over_workers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(Login(AtomicU64::new(0)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(20)))
        .mount(&server)
        .await;
    let mut login = Request::new("Login", "POST", format!("{}/login", server.uri()));
    login.seq = 1;
    login.scripts.tests = js("pm.environment.set('token', pm.response.json().token);");
    let mut me = get("Me", 2, format!("{}/me", server.uri()));
    me.headers.push(KeyValue::new("X-Token", "{{token}}"));
    me.scripts.tests = js(
        "pm.test('has token', () => pm.expect(pm.request.headers.get('X-Token')).to.match(/^tok-/));",
    );
    let dir = project_dir();
    write_collection(
        dir.path(),
        vec![("a-login.req.toml", login), ("b-me.req.toml", me)],
    );
    let report = go(
        dir.path(),
        sharded(4, |p| {
            p.executor = Executor::Iterations;
            p.vus = 8;
            p.iterations = 64;
        }),
    )
    .await;
    assert_eq!(report.stats.requests, 128);
    assert_eq!(report.stats.failed, 0, "{:?}", report.stats.errors);
    let reqs = server.received_requests().await.unwrap();
    let mut issued: Vec<String> = (0..64).map(|n| format!("tok-{n}")).collect();
    let mut used: Vec<String> = reqs
        .iter()
        .filter(|r| r.url.path() == "/me")
        .map(|r| {
            r.headers
                .get("x-token")
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    issued.sort();
    used.sort();
    assert_eq!(used, issued);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn data_rows_follow_global_user_ids_across_workers() {
    let server = ok_server(0).await;
    let mut r = get("Ping", 1, format!("{}/ping", server.uri()));
    r.headers.push(KeyValue::new("X-User", "{{user}}"));
    let dir = project_dir();
    write_collection(dir.path(), vec![("ping.req.toml", r)]);
    let (mut s, _) = spec(
        dir.path(),
        sharded(3, |p| {
            p.executor = Executor::Iterations;
            p.vus = 3;
            p.iterations = 9;
        }),
    );
    s.data = ["ann", "bob", "cy"]
        .iter()
        .map(|u| VarMap::from([("user".to_owned(), (*u).to_owned())]))
        .collect();
    let report = run(s, |_| {}).await.unwrap();
    assert_eq!(report.stats.requests, 9);
    let reqs = server.received_requests().await.unwrap();
    for u in ["ann", "bob", "cy"] {
        let n = reqs
            .iter()
            .filter(|r| r.headers.get("x-user").is_some_and(|v| v == u))
            .count();
        assert_eq!(n, 3, "{u}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_stops_every_worker_promptly() {
    let server = ok_server(50).await;
    let dir = one_request(&server);
    let (s, cancel) = spec(
        dir.path(),
        sharded(4, |p| {
            p.vus = 16;
            p.duration = "60s".into();
        }),
    );
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        c.store(true, Ordering::SeqCst);
    });
    let t = Instant::now();
    let report = run(s, |_| {}).await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    assert!(report.cancelled);
    assert!(report.stats.requests > 0);
    let seen = server.received_requests().await.unwrap().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        seen,
        "no worker keeps sending after the run returned"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abort_rule_on_merged_data_stops_all_workers() {
    let slow = ok_server(300).await;
    let dir = one_request(&slow);
    let t = Instant::now();
    let report = go(
        dir.path(),
        sharded(4, |p| {
            p.vus = 24;
            p.duration = "30s".into();
            p.thresholds = vec![ThresholdSpec {
                expr: "p95<50ms".into(),
                abort: true,
            }];
        }),
    )
    .await;
    assert!(t.elapsed() < Duration::from_secs(12), "{:?}", t.elapsed());
    assert_eq!(report.aborted_by.as_deref(), Some("p95<50ms"));
    assert!(!report.passed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_progress_reports_merged_totals() {
    let server = ok_server(10).await;
    let dir = one_request(&server);
    let mut seen = Vec::new();
    let report = run(
        spec(
            dir.path(),
            sharded(4, |p| {
                p.vus = 8;
                p.duration = "2s".into();
            }),
        )
        .0,
        |s| seen.push((s.requests, s.vus)),
    )
    .await
    .unwrap();
    assert!(seen.len() >= 4, "{seen:?}");
    // Requests only grow, and a live view saw all 8 users across the workers.
    assert!(seen.windows(2).all(|w| w[1].0 >= w[0].0));
    assert!(seen.iter().any(|(_, v)| *v == 8), "{seen:?}");
    assert_eq!(seen.last().unwrap().0, report.stats.requests);
    assert_eq!(
        server.received_requests().await.unwrap().len() as u64,
        report.stats.requests
    );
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
