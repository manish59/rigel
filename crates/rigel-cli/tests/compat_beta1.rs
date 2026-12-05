//! Golden backward-compatibility test (ADR 0030): a collection exactly as beta.1 wrote it (its
//! own `environments/`, `databases/` and `[[variables]]` in `rigel.toml`) loads, resolves and
//! runs as before, and running it writes nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use rigel_testkit::fixture::Fixture;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/beta1-legacy");

/// Copy the fixture into a fresh temp dir (tests never write into the repository).
fn copy_fixture() -> tempfile::TempDir {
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
    let t = tempfile::tempdir().unwrap();
    copy(Path::new(FIXTURE), &t.path().join("legacy"));
    t
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                out.insert(e.path(), std::fs::read(e.path()).unwrap());
            }
        }
    }
    out
}

fn run(dir: &Path, extra: &[&str]) -> (i32, serde_json::Value, String) {
    let report = dir.parent().unwrap().join("report.json");
    let out = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .arg("run")
        .arg(dir)
        .args(["--trust", "--no-interactive", "-r", "json", "--report-json"])
        .arg(&report)
        .args(extra)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("HTTP_PROXY")
        .env_remove("http_proxy")
        .env("RIGEL_TRUST_FILE", dir.parent().unwrap().join("trust.toml"))
        .output()
        .unwrap();
    let json = std::fs::read_to_string(&report)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let _ = std::fs::remove_file(&report);
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap_or(-1), json, text)
}

fn failed_tests(report: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    for r in report["results"].as_array().into_iter().flatten() {
        for t in r["tests"].as_array().into_iter().flatten() {
            if t["status"] != "passed" {
                out.push(format!("{}: {}", r["name"], t["name"]));
            }
        }
    }
    out
}

fn test_count(report: &serde_json::Value) -> usize {
    report["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["tests"].as_array().map_or(0, Vec::len))
        .sum()
}

#[test]
fn beta1_collection_loads_with_its_own_environments_connections_and_variables() {
    let t = copy_fixture();
    let root = t.path().join("legacy");
    let c = rigel_model::fs::load_collection(&root).unwrap();
    assert_eq!(c.meta.name, "Database checks");
    let keys: Vec<&str> = c.meta.variables.iter().map(|v| v.key.as_str()).collect();
    assert_eq!(keys, ["base_url", "db_host", "db_port", "db_name"]);
    let envs: Vec<&str> = c.environments.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(envs, ["local", "staging"]);
    assert_eq!(c.flatten().len(), 3);

    // No project file: the collection is its own project, as in beta.1.
    let ctx = rigel_model::project::context_for(&root);
    assert!(ctx.is_implicit());
    assert_eq!(ctx.env_dir, root.join("environments"));
    assert_eq!(ctx.connections_root, root);
    assert_eq!(ctx.id, rigel_secrets::scope_for_root(&root));
    let db = rigel_db::config::load_connection(&ctx.connections_root, "app").unwrap();
    assert_eq!(db.kind, "postgres");

    // Saving the manifest keeps the not-yet-migrated `[[variables]]`.
    rigel_model::fs::save_collection_meta(&root, &c.meta).unwrap();
    let again = rigel_model::fs::load_collection(&root).unwrap();
    assert_eq!(again.meta.variables, c.meta.variables);
}

#[test]
fn beta1_collection_runs_and_resolves_as_before_and_writes_nothing() {
    let app = Fixture::start();
    let t = copy_fixture();
    let root = t.path().join("legacy");
    let before = snapshot(&root);
    let base = format!("base_url={}", app.url());
    for extra in [
        vec!["--env-var", base.as_str()],
        vec!["-e", "staging", "--env-var", base.as_str()],
        vec!["-e", "local", "--env-var", base.as_str()],
    ] {
        let (code, report, text) = run(&root, &extra);
        assert_eq!(code, 0, "{extra:?}: {:?}\n{text}", failed_tests(&report));
        assert!(failed_tests(&report).is_empty(), "{extra:?}");
        assert_eq!(test_count(&report), 11, "{extra:?}\n{text}");
    }
    assert_eq!(
        snapshot(&root),
        before,
        "a run must not write into the collection"
    );
    assert!(!root.join(rigel_model::project::PROJECT_FILE).exists());
}
