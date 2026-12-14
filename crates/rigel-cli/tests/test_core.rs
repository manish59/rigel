//! `rigel run` test-core flags: `--seed`, `--retries`, `--no-quarantine`, `--history`.

use std::path::Path;
use std::process::Command;

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, Request, Script, ScriptLang, Scripts};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(dir: &Path, base: &str, quarantine: bool) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Flags".into(),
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
    let mut r = Request::new("down", "GET", format!("{base}/down"));
    r.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.test('ok', () => pm.response.to.have.status(200));".into(),
    });
    if quarantine {
        r.scripts.tags = vec!["quarantine".into()];
    }
    save_request(&dir.join("down.req.toml"), &r).unwrap();
}

async fn rigel(dir: &Path, args: &[&str]) -> std::process::Output {
    let dir = dir.to_path_buf();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        rigel_isolated()
            .env("RIGEL_TRUST", "1")
            .arg("run")
            .arg(&dir)
            .args(["--no-interactive", "-r", "cli"])
            .args(&args)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/down"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&s)
        .await;
    s
}

#[tokio::test(flavor = "multi_thread")]
async fn quarantine_seed_and_retries() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri(), true);

    let out = rigel(dir.path(), &["--seed", "7"]).await;
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("seed: 7"), "{text}");
    assert!(text.contains("quarantined"), "{text}");

    let out = rigel(dir.path(), &["--no-quarantine"]).await;
    assert!(!out.status.success());

    // Retries are attempted (and reported) even when they cannot help.
    let out = rigel(
        dir.path(),
        &["--retries", "2", "--retry-delay", "1", "--no-quarantine"],
    )
    .await;
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("(attempt 3)"), "{text}");
    assert_eq!(s.received_requests().await.unwrap().len(), 1 + 1 + 3);

    let out = rigel(dir.path(), &["--seed", "9007199254740992"]).await;
    assert!(!out.status.success());
}

#[tokio::test(flavor = "multi_thread")]
async fn history_is_opt_in_and_gitignored() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri(), true);

    rigel(dir.path(), &[]).await;
    assert!(!dir.path().join(".rigel").exists());

    rigel(dir.path(), &["--history"]).await;
    assert!(dir.path().join(".rigel/history/flags.json").is_file());
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".rigel/.gitignore")).unwrap(),
        "*\n"
    );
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
