//! ADR 0030 from the command line: `rigel migrate variables`, `rigel env list/copy/use/check`,
//! the selected environment used by `rigel run` without `-e`, and `--global-var` as run values.

use std::path::Path;
use std::process::{Command, Output};

use rigel_testkit::fixture::Fixture;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/beta1-legacy");

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// The beta.1 fixture in a temp dir, as `<tmp>/legacy`.
fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("legacy");
    copy(Path::new(FIXTURE), &root);
    (t, root)
}

fn rigel(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .current_dir(dir)
        .args(args)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("HTTP_PROXY")
        .env_remove("http_proxy")
        .env("RIGEL_TRUST_FILE", dir.parent().unwrap().join("trust.toml"))
        .env_remove("RIGEL_SECRET_APP_DB_USER")
        .env_remove("RIGEL_SECRET_APP_DB_PASSWORD")
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("not JSON ({e}): {}", text(o)))
}

/// `rigel run .` with a JSON report: (exit code, passed tests, failed tests).
fn run(dir: &Path, extra: &[&str]) -> (i32, usize, Vec<String>) {
    let report = dir.parent().unwrap().join("report.json");
    let mut args = vec!["run", ".", "--trust", "--no-interactive", "-r", "json"];
    let report_s = report.to_string_lossy().into_owned();
    args.extend(["--report-json", report_s.as_str()]);
    args.extend_from_slice(extra);
    let o = rigel(dir, &args);
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report).unwrap_or_default())
            .unwrap_or_else(|e| panic!("no report ({e}): {}", text(&o)));
    let (mut passed, mut failed) = (0, Vec::new());
    for r in doc["results"].as_array().into_iter().flatten() {
        for t in r["tests"].as_array().into_iter().flatten() {
            if t["status"] == "passed" {
                passed += 1;
            } else {
                failed.push(format!("{}: {}", r["name"], t["name"]));
            }
        }
    }
    (o.status.code().unwrap_or(-1), passed, failed)
}

#[test]
fn migrate_dry_run_writes_nothing_then_migrates_into_a_project() {
    let (_t, root) = fixture();
    let manifest = std::fs::read_to_string(root.join("rigel.toml")).unwrap();

    let o = rigel(&root, &["--json", "migrate", "variables", ".", "--dry-run"]);
    assert!(o.status.success(), "{}", text(&o));
    let doc = json(&o);
    assert_eq!(doc["data"]["dry_run"], true);
    assert_eq!(doc["data"]["collections"][0]["removed"], 4);
    assert_eq!(
        std::fs::read_to_string(root.join("rigel.toml")).unwrap(),
        manifest,
        "a dry run writes nothing"
    );
    assert!(!root.join(rigel_model::project::PROJECT_FILE).exists());

    let o = rigel(&root, &["--json", "migrate", "variables", "."]);
    assert!(o.status.success(), "{}", text(&o));
    let doc = json(&o);
    assert_eq!(doc["data"]["projects_created"][0]["environment"], "local");
    let after = std::fs::read_to_string(root.join("rigel.toml")).unwrap();
    assert!(!after.contains("[[variables]]"), "{after}");
    assert!(after.contains("Database checks"));
    let c = rigel_model::fs::load_collection(&root).unwrap();
    assert!(c.meta.variables.is_empty());
    for env in ["local", "staging"] {
        let e = c.environment(env).unwrap();
        for key in ["base_url", "db_host", "db_port", "db_name"] {
            assert!(e.variables.iter().any(|v| v.key == key), "{env}: {key}");
        }
    }
    // The environment's own value won over the collection default.
    let local = c.environment("local").unwrap();
    let base = local
        .variables
        .iter()
        .find(|v| v.key == "base_url")
        .unwrap();
    assert_eq!(base.value, "http://localhost:8080");

    // A second run has nothing to do.
    let o = rigel(&root, &["--json", "migrate", "variables", "."]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(json(&o)["data"]["collections"][0]["removed"], 0);
}

#[test]
fn migrated_project_runs_without_e_and_global_var_writes_run_values() {
    let app = Fixture::start();
    let (_t, root) = fixture();
    let o = rigel(&root, &["migrate", "variables", "."]);
    assert!(o.status.success(), "{}", text(&o));
    // No `-e`: the selected environment (`local`); run values beat its base_url.
    let base = format!("base_url={}", app.url());
    for flag in ["--env-var", "--global-var"] {
        let (code, passed, failed) = run(&root, &[flag, base.as_str()]);
        assert_eq!(code, 0, "{flag}: {failed:?}");
        assert_eq!(passed, 11, "{flag}: {failed:?}");
    }
    // `-e` still picks another environment.
    let (code, passed, failed) = run(&root, &["-e", "staging", "--env-var", base.as_str()]);
    assert_eq!((code, passed), (0, 11), "{failed:?}");
}

#[test]
fn env_list_copy_use_and_check() {
    let (_t, root) = fixture();
    let o = rigel(&root, &["migrate", "variables", "."]);
    assert!(o.status.success(), "{}", text(&o));

    let o = rigel(&root, &["--json", "env", "list"]);
    assert!(o.status.success(), "{}", text(&o));
    let rows = json(&o)["data"]["environments"].clone();
    let names: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["local", "staging"]);
    assert_eq!(rows[0]["selected"], true);

    // Keys only: values blank, the new file in the shared folder.
    let o = rigel(&root, &["--json", "env", "copy", "staging", "qa"]);
    assert!(o.status.success(), "{}", text(&o));
    let qa = rigel_model::fs::load_environment(&root.join("environments/qa.toml")).unwrap();
    assert_eq!(qa.name, "qa");
    assert!(qa.variables.iter().all(|v| v.value.is_empty()));
    let o = rigel(&root, &["env", "copy", "staging", "qa"]);
    assert!(!o.status.success(), "an existing name is refused");

    let o = rigel(&root, &["env", "use", "qa"]);
    assert!(o.status.success(), "{}", text(&o));
    let meta = rigel_model::project::load_project(&root).unwrap();
    assert_eq!(meta.environment.as_deref(), Some("qa"));
    let o = rigel(&root, &["env", "use", "nope"]);
    assert!(!o.status.success());

    // The selected, empty `qa` misses base_url: exit 1, the key named.
    let o = rigel(&root, &["--json", "env", "check", "--no-keychain"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let doc = json(&o);
    assert_eq!(doc["data"]["environment"], "qa");
    let missing: Vec<&str> = doc["data"]["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    assert!(missing.contains(&"base_url"), "{missing:?}");
    // `local` has every value the requests use.
    let o = rigel(&root, &["env", "check", "local", "--no-keychain"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
}
