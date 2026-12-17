//! Summary, prove and coverage on fixture projects: wiremock for HTTP, SQLite for the
//! database. No network beyond the local mock server.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rigel_assure::author::{CrossTestSpec, Expect, Save, Step, StepParams, create_cross_test};
use rigel_assure::coverage::Status;
use rigel_assure::local::{LocalRun, pick_environment};
use rigel_assure::prove::{ProveOptions, refuse_production};
use rigel_assure::summary::LineKind;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A project that is also its collection, with a `dev` environment pointing at `base`.
fn project(base: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    write(&root, "rigel-project.toml", "name = \"shop\"\n");
    write(&root, "rigel.toml", "name = \"shop\"\nformat = 1\n");
    write(
        &root,
        "environments/dev.toml",
        &format!("name = \"dev\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"{base}\"\n"),
    );
    (dir, root)
}

/// SQLite `orders` with row 201, behind the read-only connection `app`.
async fn sqlite(root: &Path) {
    let db = root.join("app.db").display().to_string().replace('\\', "/");
    write(
        root,
        "connections/databases/seed.toml",
        &format!("kind = \"sqlite\"\ndatabase = '{db}'\nallow_writes = true\n"),
    );
    write(
        root,
        "connections/databases/app.toml",
        &format!("kind = \"sqlite\"\ndatabase = '{db}'\n"),
    );
    let hub = rigel_hubs::DbHub::new(
        root.to_path_buf(),
        rigel_script::VariableScopes::default(),
        None,
        false,
        false,
    );
    for sql in [
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, status TEXT NOT NULL, total INTEGER)",
        "INSERT INTO orders (id, status, total) VALUES (201, 'NEW', 42)",
    ] {
        hub.run(
            json!({"op": "exec", "conn": "seed", "sql": sql}),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    }
    hub.close_all().await;
    std::fs::remove_file(root.join("connections/databases/seed.toml")).unwrap();
}

/// HTTP create (201, saves `order_id`) then the database row it made.
fn real_spec(folder: &str) -> CrossTestSpec {
    CrossTestSpec {
        folder: folder.into(),
        name: Some("Create order".into()),
        steps: vec![
            Step {
                kind: "http".into(),
                name: "Create order".into(),
                method: Some("POST".into()),
                url: Some("{{base_url}}/items".into()),
                json: Some(json!({"name": "x"})),
                expect_status: Some(201),
                save: Some(vec![Save {
                    var: "order_id".into(),
                    path: "id".into(),
                }]),
                ..Default::default()
            },
            Step {
                kind: "db".into(),
                name: "Order row".into(),
                connection: Some("app".into()),
                sql: Some("SELECT status, total FROM orders WHERE id = ?".into()),
                params: Some(StepParams::Sql(vec!["{{order_id}}".into()])),
                expect_rows: Some(1),
                expect: Some(vec![
                    Expect {
                        path: Some("status".into()),
                        equals: Some(json!("NEW")),
                        ..Default::default()
                    },
                    Expect {
                        path: Some("total".into()),
                        equals: Some(json!(42)),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            },
        ],
    }
}

fn item(root: &Path, rel: &str, name: &str, url: &str, tests: &str) {
    item_seq(root, rel, name, url, tests, 0)
}

fn item_seq(root: &Path, rel: &str, name: &str, url: &str, tests: &str, seq: u32) {
    let tests = if tests.is_empty() {
        String::new()
    } else {
        format!("\n[scripts.tests]\nlang = \"python\"\ncode = '''\n{tests}\n'''\n")
    };
    write(
        root,
        rel,
        &format!("name = \"{name}\"\nseq = {seq}\nmethod = \"GET\"\nurl = \"{url}\"\n{tests}"),
    );
}

#[test]
fn summary_of_a_cross_test_with_an_unchecked_step_and_custom_logic() {
    let (_d, root) = project("http://127.0.0.1:9");
    let v = create_cross_test(&root, &real_spec("flows/order")).unwrap();
    assert_eq!(v["written"], true, "{v}");
    // The summary comes back with the write.
    let lines = v["summary"].to_string();
    assert!(lines.contains("HTTP status is 201"), "{lines}");
    item_seq(
        &root,
        "flows/order/03-notify.req.toml",
        "Notify",
        "{{base_url}}/notify",
        "",
        3,
    );
    item_seq(
        &root,
        "flows/order/04-odd.req.toml",
        "Odd check",
        "{{base_url}}/odd",
        "@pm.test(\"stock was reserved\")\ndef _():\n    if not reserve_ok(pm.response):\n        raise AssertionError(\"no stock\")",
        4,
    );

    let s = rigel_assure::summarize_path(&root.join("flows/order")).unwrap();
    let text = s.to_text();
    assert_eq!(s.title, "Create order");
    assert_eq!(s.steps.len(), 4, "{text}");
    let lines = |n: usize| -> Vec<(LineKind, String)> {
        s.steps[n]
            .lines
            .iter()
            .map(|l| (l.kind, l.text.clone()))
            .collect()
    };
    assert_eq!(s.steps[0].action, "POST {{base_url}}/items", "{text}");
    assert_eq!(
        lines(0),
        [
            (LineKind::Check, "HTTP status is 201".to_owned()),
            (
                LineKind::Save,
                "saves order_id from response field `id`".to_owned()
            ),
        ],
        "{text}"
    );
    assert_eq!(
        s.steps[1].action, "reads orders on app where id = {{order_id}}",
        "{text}"
    );
    assert_eq!(
        lines(1),
        [
            (LineKind::Check, "the number of rows is 1".to_owned()),
            (
                LineKind::Check,
                "column `status` of the first row is \"NEW\"".to_owned()
            ),
            (
                LineKind::Check,
                "column `total` of the first row is 42".to_owned()
            ),
        ],
        "{text}"
    );
    assert!(s.steps[2].no_check, "{text}");
    assert_eq!(
        lines(2),
        [(
            LineKind::Warning,
            "no check: this step asserts nothing".to_owned()
        )]
    );
    assert_eq!(
        lines(3),
        [(
            LineKind::Custom,
            "“stock was reserved”: custom logic, review the code".to_owned()
        )],
        "{text}"
    );
    assert!(text.contains("1 step without a check"), "{text}");
    assert!(text.contains("⚠ no check"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn prove_flags_tautologies_and_passes_a_real_test() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/items"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 201})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"error": "down"})))
        .mount(&server)
        .await;
    let (_d, root) = project(&server.uri());
    sqlite(&root).await;
    let v = create_cross_test(&root, &real_spec("real")).unwrap();
    assert_eq!(v["written"], true, "{v}");
    // A test that asserts nothing real, and a status check that accepts any code. The
    // server answers 500 and both still pass.
    item(
        &root,
        "weak/01-always.req.toml",
        "Always",
        "{{base_url}}/ping",
        "@pm.test(\"works\")\ndef _():\n    assert True",
    );
    item(
        &root,
        "weak/02-any-status.req.toml",
        "Any status",
        "{{base_url}}/ping",
        "@pm.test(\"status ok\")\ndef _():\n    assert pm.response.code > 0",
    );

    let c = rigel_model::fs::load_collection(&root).unwrap();
    let env = pick_environment(&root, &c, Some("dev")).unwrap();
    refuse_production(env.as_ref()).unwrap();
    let local = LocalRun {
        root: root.clone(),
        environment: env,
        overrides: Default::default(),
        trust: rigel_engine::Trust::Full,
        http: rigel_engine::HttpClient::new(Some(Duration::from_secs(10))),
        store: None,
        guard: None,
        secret_resolver: None,
    };
    let prove = |scope: &'static str| {
        let local = local.clone();
        let c = c.clone();
        async move {
            rigel_assure::prove(&c, scope, ProveOptions::default(), |c, f| {
                let local = local.clone();
                async move { local.run(c, scope, f).await }
            })
            .await
            .unwrap()
        }
    };

    let real = prove("real").await;
    assert!(real.baseline_ok, "{}", real.to_text());
    assert!(real.ok(), "{}", real.to_text());
    use rigel_assure::prove::FaultKind;
    let kinds: Vec<FaultKind> = real.faults.iter().map(|f| f.kind).collect();
    assert!(kinds.contains(&FaultKind::AlteredResponse), "{kinds:?}");
    assert!(kinds.contains(&FaultKind::ExpectedValue), "{kinds:?}");
    assert!(kinds.contains(&FaultKind::SkippedStep), "{kinds:?}");
    assert!(
        real.faults.iter().all(|f| f.caught == Some(true)),
        "{}",
        real.to_text()
    );

    let weak = prove("weak").await;
    assert!(weak.baseline_ok, "{}", weak.to_text());
    assert!(!weak.ok());
    let text = weak.to_text();
    assert_eq!(weak.cannot_fail.len(), 2, "{text}");
    assert!(
        weak.cannot_fail
            .iter()
            .all(|c| c.starts_with("this test cannot fail")),
        "{text}"
    );
    assert!(
        text.contains("“Always”") && text.contains("“Any status”"),
        "{text}"
    );

    // Production is refused before anything runs.
    let prod = rigel_model::Environment {
        name: "production".into(),
        ..Default::default()
    };
    assert!(refuse_production(Some(&prod)).is_err());
}

#[test]
fn coverage_against_an_openapi_file() {
    let (_d, root) = project("http://127.0.0.1:9");
    write(
        &root,
        "openapi.yaml",
        "openapi: 3.0.3\ninfo: {title: shop, version: '1'}\npaths:\n  /items:\n    get: {responses: {'200': {description: ok}}}\n    post: {responses: {'201': {description: ok}}}\n  /items/{id}:\n    get: {responses: {'200': {description: ok}}}\n    delete: {responses: {'204': {description: ok}}}\n",
    );
    create_cross_test(&root, &real_spec("flows/order")).unwrap();
    item(
        &root,
        "misc/get-one.req.toml",
        "Get one",
        "{{base_url}}/items/42",
        "",
    );
    item(
        &root,
        "misc/health.req.toml",
        "Health",
        "{{base_url}}/health",
        "",
    );

    let cov = rigel_assure::coverage(&root, None);
    let text = cov.to_text();
    assert_eq!(cov.spec.as_deref(), Some("openapi.yaml"), "{text}");
    let status = |name: &str| {
        cov.endpoints
            .iter()
            .find(|e| e.name == name)
            .unwrap_or_else(|| panic!("{name} missing:\n{text}"))
            .status
    };
    assert_eq!(status("POST /items"), Status::Checked, "{text}");
    assert_eq!(status("GET /items/{id}"), Status::Called, "{text}");
    assert_eq!(status("GET /items"), Status::Never, "{text}");
    assert_eq!(status("DELETE /items/{id}"), Status::Never, "{text}");
    assert_eq!(cov.not_in_spec.len(), 1, "{text}");
    assert_eq!(cov.not_in_spec[0].name, "GET /health");
    assert_eq!(cov.tables.len(), 1, "{text}");
    assert_eq!(cov.tables[0].name, "orders");
    assert_eq!(cov.tables[0].status, Status::Checked);
    assert!(text.contains("2 never touched"), "{text}");
}

/// Refuses every send.
#[derive(Debug)]
struct DenyAll;

impl rigel_engine::single::SendGuard for DenyAll {
    fn check(&self, _method: &str, _url: &str) -> Result<(), String> {
        Err("denied by policy".into())
    }
}

/// RIGEL-AUDIT-001 follow-up: prove's runs pass the policy guard like any other run.
#[tokio::test]
async fn local_run_applies_the_policy_guard() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let (_d, root) = project(&server.uri());
    item(
        &root,
        "guarded/01-ping.req.toml",
        "Ping",
        "{{base_url}}/ping",
        "@pm.test(\"ok\")\ndef _():\n    assert pm.response.code == 200",
    );
    let c = rigel_model::fs::load_collection(&root).unwrap();
    let env = pick_environment(&root, &c, Some("dev")).unwrap();
    let local = LocalRun {
        root: root.clone(),
        environment: env,
        overrides: Default::default(),
        trust: rigel_engine::Trust::Full,
        http: rigel_engine::HttpClient::new(Some(Duration::from_secs(10))),
        store: None,
        guard: Some(std::sync::Arc::new(DenyAll)),
        secret_resolver: None,
    };
    local.run(c, "guarded", None).await.unwrap();
    let hits = server.received_requests().await.unwrap().len();
    assert_eq!(hits, 0, "a policy-denied send went out");
}
