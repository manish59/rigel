//! Saved run configurations, stored results and `rigel runs`.

use std::path::Path;
use std::process::{Command, Output};

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::run_config::{RunConfig, save_run_config};
use rigel_model::{Auth, CollectionMeta, Request, Script, ScriptLang, Scripts};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(dir: &Path, base: &str) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Runs".into(),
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
    for (name, p) in [("alpha", "/a"), ("beta", "/b")] {
        let mut r = Request::new(name, "GET", format!("{base}{p}"));
        r.scripts.tests = Some(Script {
            lang: ScriptLang::Js,
            code: "pm.test('status', () => pm.response.to.have.status(Number(pm.variables.get('want') || 200)));".into(),
        });
        save_request(&dir.join(format!("{name}.req.toml")), &r).unwrap();
    }
    let mut cfg = RunConfig::named("Smoke");
    cfg.selection = vec!["beta".into(), "alpha".into()];
    save_run_config(dir, &cfg).unwrap();
}

async fn rigel(dir: &Path, args: &[&str]) -> Output {
    let dir = dir.to_path_buf();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        rigel_isolated()
            .current_dir(&dir)
            .env("RIGEL_TRUST", "1")
            .args(&args)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    for p in ["/a", "/b"] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200))
            .mount(&s)
            .await;
    }
    s
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stdout)))
}

#[tokio::test(flavor = "multi_thread")]
async fn config_run_saves_a_record_and_runs_lists_shows_compares_prunes() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri());

    // `--config` finds the collection from the file, honors the order, and
    // implies --save-results.
    let out = rigel(
        dir.path(),
        &[
            "run",
            "--config",
            "runs/smoke.run.toml",
            "--no-interactive",
            "--json",
        ],
    )
    .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let v = json(&out);
    let results = v["data"]["results"].as_array().unwrap();
    assert_eq!(results[0]["name"], "beta");
    assert_eq!(results[1]["name"], "alpha");
    let id = v["data"]["record"].as_str().unwrap().to_owned();
    let rec = dir.path().join(".rigel/runs").join(&id);
    for f in [
        "summary.json",
        "junit.xml",
        "report.html",
        "snapshot.json",
        "meta.json",
    ] {
        assert!(rec.join(f).is_file(), "missing {f}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".rigel/.gitignore")).unwrap(),
        "*\n!.gitignore\n!policy.toml\n!scan-ignore\n"
    );

    // A second run with a failing change (`--env-var` overrides the config).
    let out = rigel(
        dir.path(),
        &[
            "run",
            "--config",
            "runs/smoke.run.toml",
            "--no-interactive",
            "--json",
            "--env-var",
            "want=404",
        ],
    )
    .await;
    assert_eq!(out.status.code(), Some(1));

    let out = rigel(dir.path(), &["runs", "list", "--json"]).await;
    let v = json(&out);
    let runs = v["data"]["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["success"], false);
    assert_eq!(runs[0]["config"], "Smoke");
    assert_eq!(runs[1]["id"], id.as_str());

    let out = rigel(dir.path(), &["runs", "show", "latest", "--json"]).await;
    assert_eq!(out.status.code(), Some(1));
    let v = json(&out);
    assert_eq!(v["data"]["failures"].as_array().unwrap().len(), 2);

    let out = rigel(dir.path(), &["runs", "compare", &id, "latest", "--json"]).await;
    assert_eq!(
        out.status.code(),
        Some(1),
        "newly failing tests fail the compare"
    );
    let v = json(&out);
    assert_eq!(
        v["data"]["comparison"]["newly_failing"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Human output.
    let out = rigel(dir.path(), &["runs", "list"]).await;
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("FAIL") && text.contains("pass"), "{text}");

    // Prune keeps the newest N and remembers the setting.
    let out = rigel(dir.path(), &["runs", "prune", "--keep", "1", "--json"]).await;
    assert_eq!(json(&out)["data"]["removed"].as_array().unwrap().len(), 1);
    let out = rigel(dir.path(), &["runs", "list", "--json"]).await;
    assert_eq!(json(&out)["data"]["runs"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn save_results_is_opt_in_and_masks_secrets() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri());

    rigel(dir.path(), &["run", ".", "--no-interactive"]).await;
    assert!(!dir.path().join(".rigel").exists());

    let out = rigel(
        dir.path(),
        &[
            "run",
            ".",
            "--no-interactive",
            "--save-results",
            "--env-var",
            "api_key=SUPERSECRETVALUE",
        ],
    )
    .await;
    assert!(out.status.success());
    let ids: Vec<_> = std::fs::read_dir(dir.path().join(".rigel/runs"))
        .unwrap()
        .collect();
    assert_eq!(ids.len(), 1);
    let rec = ids[0].as_ref().unwrap().path();
    for f in ["summary.json", "junit.xml", "report.html", "snapshot.json"] {
        assert!(
            !std::fs::read_to_string(rec.join(f))
                .unwrap()
                .contains("SUPERSECRETVALUE"),
            "{f}"
        );
    }
}

const KEY: &str = "SUPERSECRET-API-KEY-424242";

async fn mount_users(s: &MockServer, name: &str, stamp: &str) {
    s.reset().await;
    Mock::given(method("GET"))
        .and(path("/users"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("X-Echo-Key", KEY)
                .insert_header("Date", stamp)
                .set_body_json(serde_json::json!({
                    "updatedAt": stamp,
                    "token": KEY,
                    "users": [{"id": 7, "name": name}],
                })),
        )
        .mount(s)
        .await;
}

async fn run_smoke(dir: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        "run",
        "--config",
        "runs/smoke.run.toml",
        "--no-interactive",
        "--json",
        "--env-var",
        "api_key=SUPERSECRET-API-KEY-424242",
    ];
    args.extend_from_slice(extra);
    rigel(dir, &args).await
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_diff_baseline_and_against_baseline_exit_codes() {
    let s = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    collection(root, &s.uri());
    // Only the users request, which sends the secret API key.
    for f in ["alpha.req.toml", "beta.req.toml"] {
        std::fs::remove_file(root.join(f)).unwrap();
    }
    let mut r = Request::new("users", "GET", format!("{}/users", s.uri()));
    r.headers = vec![rigel_model::KeyValue::new("X-Api-Key", "{{api_key}}")];
    save_request(&root.join("users.req.toml"), &r).unwrap();
    save_run_config(root, &RunConfig::named("Smoke")).unwrap();
    std::fs::write(root.join("runs/diff.toml"), "ignore = [\"$.updatedAt\"]\n").unwrap();

    // No baseline yet: a configuration error (exit 4) before anything runs.
    let out = run_smoke(root, &["--against-baseline"]).await;
    assert_eq!(
        out.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    mount_users(&s, "ada", "t1").await;
    let out = run_smoke(root, &[]).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let a = json(&out)["data"]["record"].as_str().unwrap().to_owned();

    // Pin it; an upstream where only ignored and volatile fields move passes.
    let out = rigel(root, &["runs", "baseline", &a, "--json"]).await;
    assert!(out.status.success());
    assert_eq!(json(&out)["data"]["config"], "Smoke");
    mount_users(&s, "ada", "t2").await;
    let out = run_smoke(root, &["--against-baseline"]).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(json(&out)["data"]["baseline"]["differing"], 0);

    // The upstream changes a field: the run fails against the baseline.
    mount_users(&s, "grace", "t3").await;
    let out = run_smoke(root, &["--against-baseline"]).await;
    assert_eq!(out.status.code(), Some(1));
    let v = json(&out);
    assert_eq!(v["data"]["baseline"]["run"], a.as_str());
    assert_eq!(v["data"]["baseline"]["differing"], 1);
    let b = v["data"]["record"].as_str().unwrap().to_owned();

    // `runs diff` shows the changed path only (ignored path and Date hidden).
    let out = rigel(root, &["runs", "diff", &a, &b, "--json"]).await;
    assert_eq!(out.status.code(), Some(1));
    let v = json(&out);
    assert_eq!(v["data"]["differing"], 1);
    let req = &v["data"]["requests"][0];
    assert_eq!(req["key"]["path"], "users.req.toml");
    assert_eq!(req["body"].as_array().unwrap().len(), 1, "{req}");
    assert_eq!(req["body"][0]["path"], "$.users[id=7].name");
    assert_eq!(req["body"][0]["old"], "ada");
    assert_eq!(req["body"][0]["new"], "grace");
    assert!(req.get("headers").is_none(), "{req}");

    // `baseline` resolves to the pin; human output.
    let out = rigel(root, &["runs", "diff", "baseline", "latest"]).await;
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("~ $.users[id=7].name: \"ada\" -> \"grace\""),
        "{text}"
    );
    let out = rigel(root, &["runs", "diff", &a, &a]).await;
    assert!(out.status.success());

    // The API key (request header, echoed in a header and the body) is never on disk.
    for id in [&a, &b] {
        for e in std::fs::read_dir(root.join(".rigel/runs").join(id)).unwrap() {
            let p = e.unwrap().path();
            let raw = std::fs::read(&p).unwrap();
            assert!(
                !raw.windows(KEY.len()).any(|w| w == KEY.as_bytes()),
                "{} leaked the key",
                p.display()
            );
        }
        let stored = rigel_engine::run_store::responses::load_responses(root, id).unwrap();
        let all = serde_json::to_string(&stored).unwrap();
        assert!(!all.contains(KEY), "{all}");
        assert!(all.contains("***"));
    }

    // Listing and clearing pins.
    let out = rigel(root, &["runs", "baseline", "--json"]).await;
    assert_eq!(json(&out)["data"]["baselines"]["Smoke"]["run"], a.as_str());
    let out = rigel(
        root,
        &["runs", "baseline", "--clear", "--config", "Smoke", "--json"],
    )
    .await;
    assert_eq!(json(&out)["data"]["cleared"], true);

    // Responses off: nothing to diff.
    let out = run_smoke(root, &["--save-responses", "off"]).await;
    let off = json(&out)["data"]["record"].as_str().unwrap().to_owned();
    let out = rigel(root, &["runs", "diff", &a, &off]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no stored responses"));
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
