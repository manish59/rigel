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
            variables: vec![],
            auth: Auth::None,
            scripts: Scripts::default(),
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
        Command::new(env!("CARGO_BIN_EXE_rigel"))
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
