//! `rigel load`: exit codes, reports and the non-local host guard.

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, Request, Scripts};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(dir: &Path, url: &str) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Shop".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    rigel_model::project::save_project(
        dir,
        &rigel_model::project::ProjectMeta {
            name: "Test".into(),
            ..Default::default()
        },
    )
    .unwrap();
    save_request(
        &dir.join("ping.req.toml"),
        &Request::new("Ping", "GET", url),
    )
    .unwrap();
}

async fn rigel(args: Vec<String>) -> Output {
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .env("RIGEL_TRUST_FILE", "/nonexistent/trust")
            .args(&args)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_owned()).collect()
}

async fn server(delay_ms: u64) -> MockServer {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(delay_ms)))
        .mount(&srv)
        .await;
    srv
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn passing_run_writes_reports_and_exits_zero() {
    let srv = server(0).await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &format!("{}/ping", srv.uri()));
    let out = dir.path().join("report.json");
    let html = dir.path().join("report.html");
    let mut args = s(&["load", dir.path().to_str().unwrap()]);
    args.extend(s(&[
        "--vus",
        "3",
        "--duration",
        "1s",
        "--threshold",
        "p95<500ms",
        "--threshold",
        "error_rate<1%",
        "--seed",
        "1",
        "--out",
    ]));
    args.push(out.display().to_string());
    args.push("--html".into());
    args.push(html.display().to_string());
    let o = rigel(args).await;
    let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        o.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        stdout.contains("PASSED") && stdout.contains("p95"),
        "{stdout}"
    );
    // Labelled once, by the collection; no all-zero first progress line.
    let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(stderr.contains("load test: Shop against"), "{stderr}");
    assert!(stdout.contains("load test: Shop"), "{stdout}");
    assert!(!format!("{stdout}{stderr}").contains("load test: load test"));
    assert!(!stderr.contains("reqs 0 "), "{stderr}");
    let rep =
        rigel_engine::load::LoadReport::from_json(&std::fs::read_to_string(&out).unwrap()).unwrap();
    assert!(rep.passed && rep.stats.requests > 10);
    assert_eq!(rep.stats.thresholds.len(), 2);
    let h = std::fs::read_to_string(&html).unwrap();
    assert!(h.contains("<svg") && !h.contains("<script"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failing_threshold_exits_one() {
    let srv = server(250).await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &format!("{}/ping", srv.uri()));
    let o = rigel(s(&[
        "load",
        dir.path().to_str().unwrap(),
        "--rate",
        "10/s",
        "--duration",
        "1s",
        "--threshold",
        "p95<100ms",
    ]))
    .await;
    assert_eq!(
        o.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    assert!(String::from_utf8_lossy(&o.stdout).contains("FAIL"));
}

#[tokio::test]
async fn non_local_host_needs_yes() {
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), "https://api.example.com/health");
    let o = rigel(s(&[
        "load",
        dir.path().to_str().unwrap(),
        "--duration",
        "1s",
    ]))
    .await;
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("api.example.com") && err.contains("--yes"),
        "{err}"
    );
    let o = rigel(s(&["load", dir.path().to_str().unwrap(), "--dry-run"])).await;
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("need --yes"));
}

#[tokio::test]
async fn bad_input_is_a_clean_error() {
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), "http://127.0.0.1:1/x");
    for bad in [
        s(&["--threshold", "p95=3"]),
        s(&["--stage", "oops"]),
        s(&["--vus", "999999"]),
        s(&["--request", "nothing-matches"]),
    ] {
        let mut a = s(&["load", dir.path().to_str().unwrap(), "--duration", "1s"]);
        a.extend(bad);
        let o = rigel(a).await;
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains("error:"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workers_flag_shards_the_run_and_lands_in_the_report() {
    let srv = server(0).await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &format!("{}/ping", srv.uri()));
    let out = dir.path().join("report.json");
    let mut args = s(&["load", dir.path().to_str().unwrap()]);
    args.extend(s(&[
        "--vus",
        "6",
        "--iterations",
        "60",
        "--workers",
        "3",
        "--seed",
        "1",
        "--out",
    ]));
    args.push(out.display().to_string());
    let o = rigel(args).await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("3 worker thread(s)"));
    let rep =
        rigel_engine::load::LoadReport::from_json(&std::fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(rep.profile.workers, 3);
    assert_eq!(rep.stats.iterations, 60);
    assert_eq!(rep.stats.requests, 60);
}

#[tokio::test]
async fn dry_run_reports_the_worker_count_and_profiles_may_set_it() {
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), "http://127.0.0.1:9/ping");
    let o = rigel(s(&[
        "load",
        dir.path().to_str().unwrap(),
        "--vus",
        "50",
        "--workers",
        "4",
        "--dry-run",
    ]))
    .await;
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(out.contains("4 worker thread(s)"), "{out}");
    // Never more workers than users.
    let o = rigel(s(&[
        "load",
        dir.path().to_str().unwrap(),
        "--vus",
        "2",
        "--workers",
        "16",
        "--dry-run",
    ]))
    .await;
    assert!(String::from_utf8_lossy(&o.stdout).contains("2 worker thread(s)"));
    // A saved profile sets it; an old profile without the field still loads.
    std::fs::create_dir_all(dir.path().join("load")).unwrap();
    std::fs::write(
        dir.path().join("load/w.load.toml"),
        "name = \"w\"\nvus = 8\nworkers = 2\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("load/old.load.toml"),
        "name = \"old\"\nvus = 1\n",
    )
    .unwrap();
    for (p, n) in [("w", "2"), ("old", "1")] {
        let o = rigel(s(&[
            "load",
            dir.path().to_str().unwrap(),
            "--profile",
            p,
            "--dry-run",
        ]))
        .await;
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(out.contains(&format!("{n} worker thread(s)")), "{p}: {out}");
    }
}

#[tokio::test]
async fn allow_hosts_in_a_profile_passes_and_a_misplaced_key_is_named() {
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), "http://gateway/health");
    let load = dir.path().join("load");
    std::fs::create_dir_all(&load).unwrap();
    let args = |p: &str| {
        s(&[
            "load",
            dir.path().to_str().unwrap(),
            "--profile",
            p,
            "--dry-run",
        ])
    };
    std::fs::write(
        load.join("ok.load.toml"),
        "allow_hosts = [\"gateway:80\"]\n[[thresholds]]\nexpr = \"p95<1s\"\n",
    )
    .unwrap();
    let o = rigel(args("ok")).await;
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success() && !out.contains("need --yes"), "{out}");
    std::fs::write(
        load.join("bad.load.toml"),
        "[[thresholds]]\nexpr = \"p95<1s\"\nallow_hosts = [\"gateway:80\"]\n",
    )
    .unwrap();
    let o = rigel(args("bad")).await;
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("allow_hosts"), "{err}");
    // Selected by profile name, not file name: the broken sibling is reported.
    let o = rigel(args("nope")).await;
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("allow_hosts"), "{err}");
}
