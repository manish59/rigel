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
            variables: vec![],
            auth: Auth::None,
            scripts: Scripts::default(),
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
