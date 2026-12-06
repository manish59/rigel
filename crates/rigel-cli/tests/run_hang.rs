//! `rigel run` must not hang CI: requests time out, and Ctrl-C stops the run.

use std::path::Path;
use std::process::Command;
#[cfg(unix)]
use std::process::Stdio;
use std::time::{Duration, Instant};

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, Request};

/// A server that accepts connections and never answers; `accepted` fires per connection.
fn stalled_server() -> (u16, std::sync::mpsc::Receiver<()>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (tx, accepted) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for s in l.incoming().flatten() {
            held.push(s);
            let _ = tx.send(());
        }
    });
    (port, accepted)
}

fn collection(dir: &Path, port: u16) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Hang".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Default::default(),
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
    let r = Request::new("stall", "GET", format!("http://127.0.0.1:{port}/"));
    save_request(&dir.join("stall.req.toml"), &r).unwrap();
}

fn rigel(dir: &Path, extra: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.args(["run", dir.to_str().unwrap(), "--no-interactive", "--trust"])
        .args(extra)
        .env("RIGEL_TRUST_FILE", dir.join(".trust.toml"))
        .env("NO_PROXY", "127.0.0.1")
        .env_remove("HTTP_PROXY")
        .env_remove("http_proxy");
    c
}

#[test]
fn a_stalled_request_times_out_and_fails_the_run() {
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), stalled_server().0);
    let started = Instant::now();
    let o = rigel(dir.path(), &["--timeout-request", "500"])
        .output()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(
        o.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn help_documents_the_default_request_timeout() {
    let o = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(["run", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&o.stdout);
    assert!(help.contains("default 300000"), "{help}");
}

/// Two Ctrl-Cs quit at once with 130, even while a request is stalled.
#[cfg(unix)]
#[test]
fn ctrl_c_twice_quits_a_stalled_run() {
    let dir = tempfile::tempdir().unwrap();
    let (port, accepted) = stalled_server();
    collection(dir.path(), port);
    let mut child = rigel(dir.path(), &[])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until the run is blocked on the stalled request.
    accepted
        .recv_timeout(Duration::from_secs(60))
        .expect("rigel run never connected");
    let started = Instant::now();
    for _ in 0..2 {
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if started.elapsed() > Duration::from_secs(20) {
            child.kill().unwrap();
            panic!("rigel run did not stop on Ctrl-C");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(130));
}
