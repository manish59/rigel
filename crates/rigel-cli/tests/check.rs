//! `rigel check` and `rigel test auth` end to end (local servers only).

use std::path::Path;
use std::process::{Command, Output};

use rigel_model::fs::{save_collection_meta, save_environment, save_request};
use rigel_model::{Auth, CollectionMeta, Environment, Request, Scripts, Variable};
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn rigel(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(args)
        .output()
        .unwrap()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stdout)))
}

#[test]
fn tcp_open_closed_and_expectations() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port().to_string();
    let o = rigel(&["check", "tcp", "127.0.0.1", &port, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let v = json(&o);
    assert_eq!(v["command"], "check");
    assert_eq!(v["data"]["check"], "tcp");
    assert_eq!(v["data"]["result"]["open"], true);
    let o = rigel(&["check", "tcp", "127.0.0.1", &port, "--expect", "closed"]);
    assert_eq!(o.status.code(), Some(1));
    drop(l);
    let o = rigel(&["check", "tcp", "127.0.0.1", &port, "--json"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(json(&o)["data"]["result"]["status"], "closed");
    let o = rigel(&["check", "tcp", "127.0.0.1", &port, "--expect", "closed"]);
    assert_eq!(o.status.code(), Some(0));
    let o = rigel(&["check", "tcp", "127.0.0.1", &port, "--expect", "weird"]);
    assert_eq!(o.status.code(), Some(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn http_check_status_and_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/up"))
        .respond_with(ResponseTemplate::new(200).set_body_string("all good"))
        .mount(&server)
        .await;
    let url = format!("{}/up", server.uri());
    let ok = tokio::task::spawn_blocking({
        let url = url.clone();
        move || rigel(&["check", "http", &url, "--contains", "good", "--json"])
    })
    .await
    .unwrap();
    assert_eq!(ok.status.code(), Some(0), "{ok:?}");
    let bad = tokio::task::spawn_blocking(move || {
        rigel(&["check", "http", &url, "--status", "204", "--json"])
    })
    .await
    .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert_eq!(json(&bad)["data"]["ok"], false);
    // Unreachable: network failure exit code.
    let down = tokio::task::spawn_blocking(|| {
        rigel(&["check", "http", "http://127.0.0.1:1/", "--timeout", "500"])
    })
    .await
    .unwrap();
    assert_eq!(down.status.code(), Some(3), "{down:?}");
}

fn var(k: &str, v: &str) -> Variable {
    Variable {
        description: Default::default(),
        key: k.into(),
        value: v.into(),
        secret: false,
        enabled: true,
    }
}

fn collection(dir: &Path, base: &str) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            network: Default::default(),
            name: "Orders".into(),
            format: 1,
            description: None,
            auth: Auth::Bearer {
                token: "{{token}}".into(),
            },
            scripts: Scripts::default(),
            git: Default::default(),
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
        &dir.join("get.req.toml"),
        &Request::new("Get order", "GET", "{{base}}/orders/a-1"),
    )
    .unwrap();
    for (name, token) in [("userA", "tok-a"), ("userB", "tok-b")] {
        save_environment(
            dir,
            &Environment {
                name: name.into(),
                color: None,
                variables: vec![var("token", token), var("base", base)],
                hosts: Default::default(),
            },
        )
        .unwrap();
    }
}

async fn api(accepted: &'static [&'static str]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/orders/a-1"))
        .respond_with(move |req: &wiremock::Request| {
            let ok = req
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .is_some_and(|t| accepted.contains(&t));
            ResponseTemplate::new(if ok { 200 } else { 403 })
        })
        .mount(&server)
        .await;
    server
}

async fn test_auth(dir: &Path) -> (Output, Value) {
    let d = dir.to_path_buf();
    let report = dir.join("report.json");
    let o = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .current_dir(&d)
            .args([
                "test", "auth", ".", "--as", "userA", "--other", "userB", "--json",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let _ = report;
    let v = json(&o);
    (o, v)
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_tests_pass_against_a_secure_api() {
    let server = api(&["tok-a"]).await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &server.uri());
    let (o, v) = test_auth(dir.path()).await;
    assert_eq!(o.status.code(), Some(0), "{v:#}");
    let variants = v["data"]["variants"].as_array().unwrap();
    let idor = variants.iter().find(|x| x["kind"] == "idor").unwrap();
    assert_eq!(idor["passed"], true);
    assert_eq!(idor["status"], 403);
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_tests_flag_idor_and_exit_nonzero() {
    let server = api(&["tok-a", "tok-b"]).await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &server.uri());
    let (o, v) = test_auth(dir.path()).await;
    assert_eq!(o.status.code(), Some(1), "{v:#}");
    let variants = v["data"]["variants"].as_array().unwrap();
    let failed: Vec<_> = variants
        .iter()
        .filter(|x| x["passed"] == false && x["skipped"].is_null())
        .collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["kind"], "idor");
    assert_eq!(failed[0]["status"], 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_tests_write_standard_reports() {
    let server = api(&["tok-a"]).await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &server.uri());
    let d = dir.path().to_path_buf();
    let o = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .current_dir(&d)
            .args([
                "test", "auth", ".", "--as", "userA", "--other", "userB", "-r", "junit", "-r",
                "markdown",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let xml = std::fs::read_to_string(dir.path().join("rigel-auth-report.xml")).unwrap();
    assert!(xml.contains("Get order [idor]"), "{xml}");
    assert!(dir.path().join("rigel-auth-report.md").is_file());
}

/// RIGEL-AUDIT-019: `rigel test auth` honours workspace trust. An untrusted collection whose
/// request routes through its own proxy must not get the user's tokens through that proxy.
#[tokio::test(flavor = "multi_thread")]
async fn auth_tests_ignore_an_untrusted_collections_proxy() {
    let server = api(&["tok-a"]).await;
    // The collection's proxy: answers every request with 502 at once, and records it.
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", trap.local_addr().unwrap());
    let reached = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = reached.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mut c in trap.incoming().flatten() {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = c.set_read_timeout(Some(std::time::Duration::from_millis(200)));
            let _ = c.read(&mut [0u8; 4096]);
            let _ = c.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            );
        }
    });
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &server.uri());
    let mut req = Request::new("Get order", "GET", "{{base}}/orders/a-1");
    req.settings.network = Some(rigel_model::NetworkSettings {
        proxy: rigel_model::ProxySettings {
            mode: rigel_model::ProxyMode::Custom,
            url: proxy,
            ..Default::default()
        },
        ..Default::default()
    });
    save_request(&dir.path().join("get.req.toml"), &req).unwrap();
    let trust_file = dir.path().join("trust-store.toml");
    let d = dir.path().to_path_buf();
    let o = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .current_dir(&d)
            .env("RIGEL_TRUST_FILE", &trust_file)
            .env_remove("RIGEL_TRUST")
            .args([
                "test", "auth", ".", "--as", "userA", "--other", "userB", "--json",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("workspace not trusted"), "{stderr}");
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the collection's proxy received the tokens"
    );
    assert!(
        !server.received_requests().await.unwrap().is_empty(),
        "the requests go straight to the API"
    );
}

/// RIGEL-AUDIT-090: `rigel test auth` enforces the policy: a denied host gets no request.
#[tokio::test(flavor = "multi_thread")]
async fn auth_tests_follow_the_policy() {
    let server = api(&["tok-a"]).await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &server.uri());
    save_request(
        &dir.path().join("get.req.toml"),
        &Request::new("Get order", "GET", "{{base}}/orders/a-1"),
    )
    .unwrap();
    let policy = dir.path().join("deny.toml");
    std::fs::write(
        &policy,
        "version = 1\n[[rule]]\nid = \"no-local\"\ndeny_hosts = [\"127.0.0.1\"]\n",
    )
    .unwrap();
    let (d, p) = (dir.path().to_path_buf(), policy.clone());
    let o = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .current_dir(&d)
            .env("RIGEL_TRUST", "1")
            .env_remove("RIGEL_POLICY")
            .args([
                "test", "auth", ".", "--as", "userA", "--other", "userB", "--json",
            ])
            .arg("--policy")
            .arg(&p)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}
