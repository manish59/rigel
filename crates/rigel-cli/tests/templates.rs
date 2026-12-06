//! Starter templates through the real binary: `rigel new --list-templates`, `rigel new
//! --template <id>`, and every template run against its own local mock
//! (`rigel mock --from api.yaml`). No network: the templates that need a real service
//! (database, messaging, end-to-end) must fail with a clear "connect your ..." message,
//! never a crash or a hang.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use serde_json::Value;

/// Every starter id; must match `rigel_workspace::scaffold::templates::STARTERS`.
const STARTERS: &[&str] = &[
    "api-checks",
    "auth",
    "crud-flow",
    "data-driven",
    "contract",
    "graphql",
    "realtime",
    "database",
    "messaging",
    "e2e",
    "load",
    "mock",
];

/// Environment variables that would change what a run sees; removed from every child.
const SCRUB: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "RIGEL_SECRET_APP_DB_USER",
    "RIGEL_SECRET_APP_DB_PASSWORD",
    "RIGEL_SECRET_AWS_ACCESS_KEY_ID",
    "RIGEL_SECRET_AWS_SECRET_ACCESS_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
];

fn rigel_in(dir: &Path, trust: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rigel"));
    cmd.args(args)
        .current_dir(dir)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("RIGEL_TRUST_FILE", trust);
    for k in SCRUB {
        cmd.env_remove(k);
    }
    cmd.output().unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// A collection created with `rigel new <tmp>/c --template <id>` (trusted, as `rigel new`
/// trusts what it creates): `<tmp>/c` becomes a project, the collection is
/// `<tmp>/c/collections/c`.
struct Created {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    trust: PathBuf,
}

impl Created {
    fn new(id: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("c");
        let trust = tmp.path().join("trust.toml");
        let o = rigel_in(
            tmp.path(),
            &trust,
            &["--json", "new", root.to_str().unwrap(), "--template", id],
        );
        assert!(o.status.success(), "{id}: {}", text(&o));
        let doc: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(doc["command"], "new");
        assert_eq!(doc["data"]["template"], id);
        assert!(root.join("rigel-project.toml").is_file(), "{id}");
        let root = PathBuf::from(doc["data"]["path"].as_str().unwrap());
        assert!(
            root.ends_with("c/collections/c"),
            "{id}: {}",
            root.display()
        );
        Created {
            _tmp: tmp,
            root,
            trust,
        }
    }

    fn rigel(&self, args: &[&str]) -> Output {
        rigel_in(&self.root, &self.trust, args)
    }

    /// `rigel --json run . <args>`: the run summary.
    fn run(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json", "run", "."];
        all.extend_from_slice(args);
        let o = self.rigel(&all);
        let doc: Value = serde_json::from_slice(&o.stdout)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", text(&o)));
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(
            !stderr.to_ascii_lowercase().contains("warning"),
            "warnings: {stderr}"
        );
        assert_eq!(doc["warnings"], Value::Array(vec![]), "{doc}");
        doc
    }

    /// `rigel mock --from api.yaml --port 0 <extra>`.
    fn mock(&self, extra: &[&str]) -> Mock {
        let spec = self.root.join("api.yaml");
        let mut child = Command::new(env!("CARGO_BIN_EXE_rigel"))
            .args(["mock", "--from", spec.to_str().unwrap(), "--port", "0"])
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let addr = loop {
            let line = lines.next().expect("mock exited early").unwrap();
            if line.starts_with("mocking ")
                && let Some(rest) = line.split("http://").nth(1)
            {
                break rest.trim().to_owned();
            }
        };
        std::thread::spawn(move || for _ in lines {});
        Mock {
            child,
            base: format!("base_url=http://{addr}"),
        }
    }
}

/// A running `rigel mock`; killed on drop.
struct Mock {
    child: Child,
    /// `base_url=<mock>`, ready for `--env-var`.
    base: String,
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Every request and test passed, and at least `min_tests` ran.
fn assert_green(doc: &Value, min_tests: usize) {
    let pretty = serde_json::to_string_pretty(doc).unwrap();
    assert_eq!(doc["exit_code"], 0, "{pretty}");
    let tests = all_tests(doc);
    for (req, t) in &tests {
        assert_eq!(t["status"], "passed", "{req}: {t}");
    }
    assert!(
        tests.len() >= min_tests,
        "only {} tests: {pretty}",
        tests.len()
    );
}

fn all_tests(doc: &Value) -> Vec<(String, Value)> {
    doc["data"]["results"]
        .as_array()
        .expect("results")
        .iter()
        .flat_map(|r| {
            let name = r["name"].as_str().unwrap_or_default().to_owned();
            r["tests"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |t| (name.clone(), t))
        })
        .collect()
}

/// The run failed on tests (exit 1, not a configuration or crash exit), every failure
/// says which service to connect, and every HTTP test against the mock passed.
fn assert_needs_service(doc: &Value, services: &[&str]) {
    let pretty = serde_json::to_string_pretty(doc).unwrap();
    assert_eq!(doc["exit_code"], 1, "{pretty}");
    let mut failures = String::new();
    for r in doc["data"]["results"].as_array().unwrap() {
        if let Some(e) = r["error"].as_str() {
            failures.push_str(e);
            failures.push('\n');
        }
        for t in r["tests"].as_array().into_iter().flatten() {
            if t["status"] != "passed" {
                let msg = t.to_string();
                assert!(
                    msg.contains("connect your") || msg.contains("Sign in to"),
                    "{}: unclear failure {msg}",
                    r["name"]
                );
                failures.push_str(&msg);
                failures.push('\n');
            }
        }
    }
    for s in services {
        assert!(failures.contains(s), "no `{s}` in failures:\n{failures}");
    }
}

#[test]
fn list_templates_text_and_json() {
    let o = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(["new", "--list-templates"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    for id in ["empty", "example"].iter().chain(STARTERS) {
        assert!(
            out.lines().any(|l| l.starts_with(&format!("{id} "))),
            "{id}: {out}"
        );
    }
    assert!(out.contains("[needs Postgres]"), "{out}");

    let o = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(["--json", "new", "--list-templates"])
        .output()
        .unwrap();
    assert!(o.status.success());
    let doc: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["command"], "new");
    assert_eq!(doc["ok"], true);
    let list = doc["data"]["templates"].as_array().unwrap();
    let ids: Vec<&str> = list.iter().map(|t| t["id"].as_str().unwrap()).collect();
    let mut want = vec!["empty", "example"];
    want.extend_from_slice(STARTERS);
    assert_eq!(ids, want);
    for t in list {
        assert!(!t["name"].as_str().unwrap().is_empty());
        assert!(!t["description"].as_str().unwrap().is_empty());
        assert_eq!(t["offline"], t.get("needs").is_none(), "{t}");
    }
    let by_id = |id: &str| list.iter().find(|t| t["id"] == id).unwrap().clone();
    assert_eq!(by_id("api-checks")["offline"], true);
    assert_eq!(by_id("database")["offline"], false);
}

#[test]
fn new_defaults_to_the_example_and_refuses_unknown_templates() {
    let tmp = tempfile::tempdir().unwrap();
    let trust = tmp.path().join("trust.toml");
    let o = rigel_in(tmp.path(), &trust, &["new", "plain"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        tmp.path()
            .join("plain/collections/plain/examples/get.req.toml")
            .exists()
    );
    assert!(tmp.path().join("plain/rigel-project.toml").exists());

    let o = rigel_in(tmp.path(), &trust, &["new", "e", "--template", "empty"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!tmp.path().join("e/collections/e/examples").exists());

    let o = rigel_in(tmp.path(), &trust, &["new", "x", "--template", "nope"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("api-checks"), "{}", text(&o));
    assert!(!tmp.path().join("x").exists());

    let o = rigel_in(tmp.path(), &trust, &["--json", "new", "y", "-t", "nope"]);
    assert_eq!(o.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(doc["error"]["kind"], "usage");

    // A folder with files becomes the project; the starter goes under collections/ and
    // never overwrites what is there.
    std::fs::create_dir(tmp.path().join("busy")).unwrap();
    std::fs::write(tmp.path().join("busy/README.md"), "mine").unwrap();
    let o = rigel_in(tmp.path(), &trust, &["new", "busy", "-t", "mock"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("busy/README.md")).unwrap(),
        "mine"
    );
    assert!(tmp.path().join("busy/collections/busy/README.md").is_file());
    // A second collection of that name is refused.
    let o = rigel_in(tmp.path(), &trust, &["new", "busy", "-t", "mock"]);
    assert!(!o.status.success());

    // Human output says how to run it.
    let o = rigel_in(tmp.path(), &trust, &["new", "m", "-t", "mock"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("rigel mock --from"), "{out}");
    assert!(out.contains("README.md"), "{out}");
    let o = rigel_in(tmp.path(), &trust, &["new", "d", "-t", "database"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("It needs Postgres"));
}

#[test]
fn every_template_has_a_clean_spec_and_no_secrets() {
    for id in STARTERS {
        let c = Created::new(id);
        if c.root.join("api.yaml").exists() {
            let o = c.rigel(&["lint", "api.yaml"]);
            assert!(o.status.success(), "{id}: {}", text(&o));
            let out = text(&o);
            assert!(
                out.contains("0 error(s)") || out.contains("no problems found"),
                "{id}: {out}"
            );
        }
        let o = c.rigel(&["scan", "secrets", "."]);
        assert!(o.status.success(), "{id}: {}", text(&o));
    }
}

#[test]
fn api_checks_runs_green_offline() {
    let c = Created::new("api-checks");
    let m = c.mock(&["--validate"]);
    assert_green(&c.run(&["--env-var", &m.base]), 18);
}

#[test]
fn auth_runs_green_offline() {
    let c = Created::new("auth");
    let m = c.mock(&[]);
    assert_green(&c.run(&["--env-var", &m.base]), 13);
}

#[test]
fn crud_flow_runs_green_offline() {
    let c = Created::new("crud-flow");
    let m = c.mock(&["--validate"]);
    let doc = c.run(&["--env-var", &m.base]);
    assert_green(&doc, 11);
    assert_eq!(doc["data"]["results"].as_array().unwrap().len(), 5);
}

#[test]
fn data_driven_runs_green_offline_with_csv_json_and_the_saved_run() {
    let c = Created::new("data-driven");
    let m = c.mock(&[]);
    assert_green(&c.run(&["--env-var", &m.base]), 2);
    for extra in [
        vec!["-d", "data/signups.csv"],
        vec!["-d", "data/signups.json"],
        vec!["--config", "runs/all-rows.run.toml"],
    ] {
        let mut args = vec!["--env-var", m.base.as_str()];
        args.extend(extra);
        let doc = c.run(&args);
        assert_green(&doc, 6);
        assert_eq!(doc["data"]["stats"]["iterations"], 3, "{args:?}: {doc}");
        let statuses: Vec<u64> = doc["data"]["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["status"].as_u64())
            .collect();
        assert_eq!(statuses, [201, 201, 422], "{args:?}");
    }
}

#[test]
fn contract_runs_green_offline_with_contract_checks() {
    let c = Created::new("contract");
    let m = c.mock(&["--validate"]);
    let doc = c.run(&["--env-var", &m.base, "--contract", "api.yaml"]);
    assert_green(&doc, 9);
    let contract = all_tests(&doc)
        .into_iter()
        .filter(|(_, t)| {
            t["name"]
                .as_str()
                .unwrap_or_default()
                .starts_with("contract: ")
        })
        .count();
    assert_eq!(contract, 4, "{doc}");
}

#[test]
fn graphql_runs_green_offline() {
    let c = Created::new("graphql");
    let m = c.mock(&["--validate"]);
    assert_green(&c.run(&["--env-var", &m.base]), 8);
}

#[test]
fn mock_runs_green_offline() {
    let c = Created::new("mock");
    let m = c.mock(&["--validate"]);
    assert_green(&c.run(&["--env-var", &m.base]), 9);
}

#[test]
fn load_runs_green_offline_and_its_profile_passes() {
    let c = Created::new("load");
    let m = c.mock(&[]);
    assert_green(&c.run(&["--env-var", &m.base]), 4);
    let o = c.rigel(&[
        "--json",
        "load",
        ".",
        "--profile",
        "smoke",
        "--env-var",
        &m.base,
        "--stage",
        "1s:2",
    ]);
    assert!(o.status.success(), "{}", text(&o));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(report["passed"], true, "{report}");
    assert!(report["stats"]["requests"].as_u64().unwrap() > 0);
    assert_eq!(report["stats"]["failed"], 0);
    assert_eq!(report["stats"]["thresholds"].as_array().unwrap().len(), 2);
}

#[test]
fn realtime_sse_runs_offline_websocket_on_a_local_server_grpc_fails_clearly() {
    let c = Created::new("realtime");
    let m = c.mock(&[]);
    let ws = rigel_testkit::ws::ws_echo();
    let ws_url = format!("ws_url={}", ws.ws_url());
    let doc = c.run(&[
        "--env-var",
        &m.base,
        "--env-var",
        &ws_url,
        "--env-var",
        "grpc_target=127.0.0.1:1",
    ]);
    let results = doc["data"]["results"].as_array().unwrap();
    let by = |prefix: &str| {
        results
            .iter()
            .find(|r| r["name"].as_str().unwrap().starts_with(prefix))
            .unwrap()
    };
    for prefix in ["01", "02"] {
        let r = by(prefix);
        let tests = r["tests"].as_array().unwrap();
        assert!(!tests.is_empty(), "{r}");
        for t in tests {
            assert_eq!(t["status"], "passed", "{prefix}: {r}");
        }
    }
    assert_needs_service(&doc, &["connect your gRPC server"]);

    // Without a WebSocket server: a clear message too, quickly.
    let doc = c.run(&[
        "--env-var",
        &m.base,
        "--env-var",
        "ws_url=ws://127.0.0.1:1/ws",
        "--env-var",
        "grpc_target=127.0.0.1:1",
    ]);
    assert_needs_service(
        &doc,
        &["connect your WebSocket server", "connect your gRPC server"],
    );
}

#[test]
fn database_loads_and_asks_to_connect_postgres() {
    let c = Created::new("database");
    let m = c.mock(&[]);
    for env in [&[][..], &["-e", "local"][..]] {
        let mut args = vec!["--env-var", m.base.as_str(), "--env-var", "db_port=1"];
        args.extend_from_slice(env);
        assert_needs_service(&c.run(&args), &["connect your Postgres"]);
    }
    // The connection exists only in local and staging.
    let o = c.rigel(&["db", "list", "."]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("app"), "{}", text(&o));
}

#[test]
fn messaging_loads_and_asks_to_connect_kafka_and_sqs() {
    let c = Created::new("messaging");
    let m = c.mock(&[]);
    let started = std::time::Instant::now();
    let doc = c.run(&[
        "--env-var",
        &m.base,
        "--env-var",
        "kafka_brokers=127.0.0.1:1",
    ]);
    assert_needs_service(&doc, &["connect your Kafka", "Sign in to jobs"]);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "a missing broker must not hang the run"
    );
}

#[test]
fn e2e_loads_and_asks_to_connect_postgres_kafka_and_capture() {
    let c = Created::new("e2e");
    let m = c.mock(&[]);
    let doc = c.run(&[
        "--env-var",
        &m.base,
        "--env-var",
        "kafka_brokers=127.0.0.1:1",
        "--env-var",
        "db_port=1",
    ]);
    assert_needs_service(
        &doc,
        &["connect your Postgres", "connect your Kafka", "--capture"],
    );
    // The HTTP calls themselves passed against the mock.
    let passed: Vec<String> = all_tests(&doc)
        .into_iter()
        .filter(|(_, t)| t["status"] == "passed")
        .map(|(_, t)| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        passed.contains(&"sign-up accepted".to_owned()),
        "{passed:?}"
    );
    assert!(passed.contains(&"verified".to_owned()), "{passed:?}");
}
