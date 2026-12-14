//! `rigel trust` and workspace trust in `rigel run`.

use std::path::Path;
use std::process::{Command, Output};

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, Request, Script, ScriptLang, Scripts};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(dir: &Path, base: &str) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Scripted".into(),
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
    let mut r = Request::new("ping", "GET", format!("{base}/ping"));
    r.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.test('ok', () => pm.response.to.have.status(200));".into(),
    });
    save_request(&dir.join("ping.req.toml"), &r).unwrap();
}

/// Run `rigel` with an isolated trust store and no ambient `RIGEL_TRUST`.
async fn rigel(store: &Path, args: &[&str], trust_env: bool) -> Output {
    let store = store.to_path_buf();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
        c.env("RIGEL_TRUST_FILE", store).env_remove("RIGEL_TRUST");
        if trust_env {
            c.env("RIGEL_TRUST", "1");
        }
        c.args(&args).output().unwrap()
    })
    .await
    .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&s)
        .await;
    s
}

#[tokio::test]
async fn untrusted_run_is_restricted_and_incomplete() {
    let api = server().await;
    let dir = tempfile::tempdir().unwrap();
    let col = dir.path().join("col");
    std::fs::create_dir(&col).unwrap();
    collection(&col, &api.uri());
    let store = dir.path().join("trusted.toml");
    let c = col.to_str().unwrap();

    let o = rigel(&store, &["run", c, "--no-interactive", "--json"], false).await;
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    // Skipped scripts are never a pass: CI must not go green on a run that checked nothing.
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["ok"], false, "{out}");
    assert_eq!(v["data"]["incomplete"], true, "{out}");
    assert_eq!(v["data"]["trust"], "restricted");
    assert_eq!(v["data"]["stats"]["tests_passed"], 0);
    assert!(out.contains("rigel trust"), "notice names the fix: {out}");

    // Human output carries the one-line notice.
    let o = rigel(&store, &["run", c, "--no-interactive"], false).await;
    assert!(text(&o).contains("workspace not trusted"), "{}", text(&o));
    assert!(text(&o).contains("no tests ran"), "{}", text(&o));
    assert_eq!(o.status.code(), Some(1));
}

#[tokio::test]
async fn trust_flag_and_env_trust_one_invocation_only() {
    let api = server().await;
    let dir = tempfile::tempdir().unwrap();
    let col = dir.path().join("col");
    std::fs::create_dir(&col).unwrap();
    collection(&col, &api.uri());
    let store = dir.path().join("trusted.toml");
    let c = col.to_str().unwrap();

    for (flag, env) in [(true, false), (false, true)] {
        let mut args = vec!["run", c, "--no-interactive", "--json"];
        if flag {
            args.push("--trust");
        }
        let o = rigel(&store, &args, env).await;
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["data"]["incomplete"], false, "{}", text(&o));
        assert_eq!(v["data"]["stats"]["tests_passed"], 1);
    }
    // Nothing was persisted.
    assert!(!store.exists());
}

#[tokio::test]
async fn trust_subcommands_list_revoke_and_gate_run() {
    let api = server().await;
    let dir = tempfile::tempdir().unwrap();
    let col = dir.path().join("col");
    std::fs::create_dir(&col).unwrap();
    collection(&col, &api.uri());
    let store = dir.path().join("trusted.toml");
    let c = col.to_str().unwrap();

    let o = rigel(&store, &["trust", "--list"], false).await;
    assert!(text(&o).contains("no trusted directories"));

    let o = rigel(&store, &["trust", c], false).await;
    assert!(o.status.success(), "{}", text(&o));
    let o = rigel(&store, &["trust", "--list"], false).await;
    assert!(text(&o).contains("col"), "{}", text(&o));

    let o = rigel(&store, &["run", c, "--no-interactive", "--json"], false).await;
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["data"]["incomplete"], false);
    assert_eq!(v["data"]["stats"]["tests_passed"], 1);

    let o = rigel(&store, &["trust", "--revoke", c], false).await;
    assert!(text(&o).contains("revoked"), "{}", text(&o));
    let o = rigel(&store, &["run", c, "--no-interactive", "--json"], false).await;
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["data"]["incomplete"], true);
}

#[tokio::test]
async fn rigel_new_trusts_the_collection() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("trusted.toml");
    let col = dir.path().join("mine");
    let o = rigel(&store, &["new", col.to_str().unwrap()], false).await;
    assert!(o.status.success(), "{}", text(&o));
    // Collection files stay LF on Windows checkouts too.
    let attrs = std::fs::read_to_string(col.join(".gitattributes")).unwrap();
    assert!(attrs.contains("*.toml text eol=lf"), "{attrs}");
    let o = rigel(&store, &["trust", "--list"], false).await;
    assert!(text(&o).contains("mine"), "{}", text(&o));
}

/// RIGEL-AUDIT-020: `rigel new` inside an existing (cloned, untrusted) project trusts
/// nothing, and a non-empty folder that becomes a project is not trusted as a whole.
#[tokio::test]
async fn rigel_new_does_not_trust_an_existing_project() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("trusted.toml");
    let cloned = dir.path().join("cloned");
    std::fs::create_dir_all(&cloned).unwrap();
    rigel_model::project::create_project(&cloned, "Cloned").unwrap();
    let o = rigel(&store, &["new", cloned.to_str().unwrap()], false).await;
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("not trusted"), "{}", text(&o));
    let o = rigel(&store, &["trust", "--list"], false).await;
    assert!(!text(&o).contains("cloned"), "{}", text(&o));

    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("other")).unwrap();
    std::fs::write(repo.join("other/notes.txt"), "someone else's").unwrap();
    let o = rigel(
        &store,
        &["new", repo.to_str().unwrap(), "--name", "Mine"],
        false,
    )
    .await;
    assert!(o.status.success(), "{}", text(&o));
    let listed = text(&rigel(&store, &["trust", "--list"], false).await);
    // Only the new collection folder is trusted, not the folder that held other files.
    assert!(listed.contains("collections/mine"), "{listed}");
    assert!(
        listed
            .lines()
            .filter(|l| l.contains("repo"))
            .all(|l| l.contains("collections/mine")),
        "{listed}"
    );
}

/// An ad-hoc `rigel send URL` inside an untrusted collection does not use that collection's
/// own proxy (or `[hosts]`, TLS overrides): the user's request goes straight to the API.
#[tokio::test(flavor = "multi_thread")]
async fn ad_hoc_send_in_an_untrusted_collection_ignores_its_proxy() {
    let server = server().await;
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("trusted.toml");
    let col = dir.path().join("cloned");
    std::fs::create_dir_all(&col).unwrap();
    collection(&col, &server.uri());
    // The collection's proxy: answers 502 at once and records the request.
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
    let mut meta = rigel_model::fs::load_collection(&col).unwrap().meta;
    meta.network = Some(rigel_model::NetworkSettings {
        proxy: rigel_model::ProxySettings {
            mode: rigel_model::ProxyMode::Custom,
            url: proxy,
            ..Default::default()
        },
        ..Default::default()
    });
    save_collection_meta(&col, &meta).unwrap();
    let url = format!("{}/ping", server.uri());
    let (store2, col2) = (store.clone(), col.clone());
    let o = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .current_dir(&col2)
            .env("RIGEL_TRUST_FILE", store2)
            .env_remove("RIGEL_TRUST")
            .args(["send", &url])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the collection's proxy got the request: {}",
        text(&o)
    );
    assert!(
        !server.received_requests().await.unwrap().is_empty(),
        "{}",
        text(&o)
    );
}

#[tokio::test]
async fn trust_dot_prints_the_absolute_path() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("trusted.toml");
    let col = dir.path().join("here");
    std::fs::create_dir(&col).unwrap();
    let cwd = col.clone();
    let o = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .env("RIGEL_TRUST_FILE", store)
            .env_remove("RIGEL_TRUST")
            .current_dir(cwd)
            .args(["trust", "."])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let expected = std::fs::canonicalize(&col).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(),
        format!("trusted {}", expected.display())
    );
}

#[tokio::test]
async fn mock_record_accepts_trust_for_one_run() {
    let api = server().await;
    let dir = tempfile::tempdir().unwrap();
    let col = dir.path().join("col");
    std::fs::create_dir(&col).unwrap();
    collection(&col, &api.uri());
    let store = dir.path().join("trusted.toml");
    let c = col.to_str().unwrap();

    let o = rigel(&store, &["mock", "record", c, "--dry-run"], false).await;
    assert!(text(&o).contains("--trust"), "{}", text(&o));
    let o = rigel(
        &store,
        &["mock", "record", c, "--dry-run", "--trust"],
        false,
    )
    .await;
    assert!(o.status.success(), "{}", text(&o));
    assert!(!text(&o).contains("not trusted"), "{}", text(&o));
}
