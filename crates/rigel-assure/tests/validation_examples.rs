//! The four validation example projects (`examples/validation-*`) must stay loadable, clean
//! under `rigel validate`, fully traced, and (Databricks) runnable as a protocol against a
//! local mock. No network.

use std::path::{Path, PathBuf};

use rigel_assure::protocol::{ProtocolOptions, StepResult, run_protocol, verify};
use rigel_assure::trace::{project_problems, test_items, traceability};
use rigel_model::Phase;
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const PLATFORMS: [&str; 4] = ["databricks", "aws", "snowflake", "postgres"];

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(format!("validation-{name}"))
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).unwrap();
        }
    }
}

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            all_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// The tool qualification project (`docs/qualification/project`).
fn qualification() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/qualification/project")
}

#[test]
fn every_example_loads_and_is_fully_traced() {
    for name in PLATFORMS {
        let root = example(name);
        assert!(root.join("README.md").is_file(), "{name}: README.md");
        check_project(name, &root, true);
    }
    check_project("qualification", &qualification(), false);
}

fn check_project(name: &str, root: &Path, full_protocol: bool) {
    let root = root.to_path_buf();
    let reqs = rigel_model::validation::load_requirements(&root)
        .unwrap_or_else(|e| panic!("{name}: requirements: {e}"));
    assert!(
        (5..=8).contains(&reqs.len()),
        "{name}: {} requirements",
        reqs.len()
    );

    let mut items = Vec::new();
    let collections = rigel_model::project::find_collections(&root);
    assert_eq!(collections.len(), 1, "{name}");
    for c in &collections {
        let coll = rigel_model::fs::load_collection(c)
            .unwrap_or_else(|e| panic!("{name}: collection: {e}"));
        let prefix = c
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        items.extend(test_items(&coll, &prefix));
    }
    // Every item is a protocol step with a phase and a plain-English expectation.
    for t in &items {
        assert!(
            t.phase.is_some() && t.expected.is_some(),
            "{name}: {}",
            t.path
        );
    }
    if full_protocol {
        // The platform examples cover all three phases and include a manual step.
        for phase in [Phase::Iq, Phase::Oq, Phase::Pq] {
            assert!(
                items.iter().any(|t| t.phase == Some(phase)),
                "{name}: {phase:?}"
            );
        }
        assert!(
            items.iter().any(|t| t.manual),
            "{name}: needs a manual step"
        );
    }

    let t = traceability(&reqs, &items, None);
    assert!(t.problems.is_empty(), "{name}: {:?}", t.problems);
    assert!(t.rows.iter().all(|r| !r.tests.is_empty()), "{name}");
    // Same check `rigel validate` adds for a project.
    let p = project_problems(&root);
    assert!(p.is_empty(), "{name}: {p:?}");
}

#[test]
fn examples_hold_no_literal_secrets_and_no_writes() {
    for name in PLATFORMS {
        let mut files = Vec::new();
        all_files(&example(name), &mut files);
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            let up = text.to_ascii_uppercase();
            for w in [
                "INSERT INTO",
                "UPDATE ",
                "DELETE FROM",
                "DROP ",
                "TRUNCATE",
                "ALLOW_WRITES = TRUE",
            ] {
                // Prose (READMEs, requirement texts, manual instructions) may name them;
                // the SQL in request items must not.
                let is_item = f.to_string_lossy().ends_with(".req.toml");
                if is_item {
                    assert!(!up.contains(w), "{}: {w}", f.display());
                }
            }
        }
        // Secrets are declared secret and empty in the environment.
        let env = std::fs::read_to_string(example(name).join("environments/qa.toml")).unwrap();
        assert!(env.contains("secret = true"), "{name}");
        assert!(!env.contains("eyJ"), "{name}: looks like a JWT");
    }
}

/// A fake Databricks workspace: answers statements by the alias of the column they select.
struct Workspace;

impl Respond for Workspace {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let auth = req
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if req.url.path().starts_with("/api/2.1/jobs/get") {
            return ResponseTemplate::new(200).set_body_json(json!({
                "job_id": 123456789,
                "settings": {"schedule": {"quartz_cron_expression": "0 0 2 * * ?", "pause_status": "UNPAUSED"}}
            }));
        }
        if auth.ends_with("restricted-token") {
            return ResponseTemplate::new(403)
                .set_body_json(json!({"error_code": "PERMISSION_DENIED", "message": "no access"}));
        }
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let sql = body["statement"].as_str().unwrap_or_default();
        let value = if sql.contains("AS tbl") {
            "1"
        } else if sql.contains("AS cols") {
            "6"
        } else {
            "0"
        };
        ResponseTemplate::new(200).set_body_json(json!({
            "statement_id": "01",
            "status": {"state": "SUCCEEDED"},
            "result": {"data_array": [[value]]}
        }))
    }
}

/// Copy the Databricks example, point it at `base` and give it tokens.
fn databricks_copy(base: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    copy_dir(&example("databricks"), tmp.path());
    let env_path = tmp.path().join("environments/qa.toml");
    let env = std::fs::read_to_string(&env_path).unwrap();
    let env = env
        .replace("https://dbc-REPLACE-ME.cloud.databricks.com", base)
        .replace(
            "key = \"databricks_token\"\nvalue = \"\"",
            "key = \"databricks_token\"\nvalue = \"ok-token\"",
        )
        .replace(
            "key = \"databricks_restricted_token\"\nvalue = \"\"",
            "key = \"databricks_restricted_token\"\nvalue = \"restricted-token\"",
        );
    assert!(env.contains("restricted-token") && env.contains("ok-token"));
    std::fs::write(env_path, env).unwrap();
    tmp
}

#[tokio::test(flavor = "multi_thread")]
async fn databricks_protocol_passes_against_a_mock_workspace() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(Workspace)
        .mount(&server)
        .await;
    let tmp = databricks_copy(&server.uri());
    let out = tmp.path().join("evidence-out");

    let mut o = ProtocolOptions::new(tmp.path(), "Ada Tester");
    o.trust = rigel_engine::Trust::Full;
    o.environment = Some("qa".into());
    o.out = Some(out.clone());
    let run = run_protocol(o).await.unwrap();

    let ev = &run.evidence;
    assert_eq!(ev.environment.as_deref(), Some("qa"));
    // 3 IQ + 5 OQ + 1 PQ automated steps, plus the manual dashboard check.
    assert_eq!(
        ev.steps.len(),
        10,
        "{:?}",
        ev.steps.iter().map(|s| &s.path).collect::<Vec<_>>()
    );
    for s in ev.steps.iter().filter(|s| !s.is_manual()) {
        assert_eq!(s.result, StepResult::Pass, "{}: {}", s.path, s.actual);
    }
    let manual: Vec<_> = ev.steps.iter().filter(|s| s.is_manual()).collect();
    assert_eq!(manual.len(), 1);
    assert_eq!(manual[0].result, StepResult::Pending);
    assert!(ev.deviations.is_empty(), "{:?}", ev.deviations);
    assert_eq!(ev.pending(), 1);
    // Every requirement but the manual one passed; the manual one waits for a signature.
    for t in &ev.traceability {
        let want = if t.requirement == "REQ-008" {
            "not-run"
        } else {
            "pass"
        };
        assert_eq!(t.status, want, "{}", t.requirement);
    }
    // The copy is not a git repository, so this is a dry run (and says so).
    assert!(ev.dry_run);

    // Tokens never reach the evidence; the folder verifies.
    for f in {
        let mut v = Vec::new();
        all_files(&out, &mut v);
        v
    } {
        let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
        assert!(!text.contains("ok-token"), "{}", f.display());
        assert!(!text.contains("restricted-token"), "{}", f.display());
    }
    assert!(verify(&out).unwrap().ok());
}
