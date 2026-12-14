//! Validation protocols over MCP: an agent adds requirements, creates an automated and a
//! manual test case, checks traceability, runs the protocol (with the human's approval) and
//! verifies the evidence. No network: wiremock serves the API.

mod common;

use std::path::{Path, PathBuf};

use common::{Session, TestClient};
use rigel_mcp::{McpConfig, RigelMcp};
use rigel_model::fs::{save_collection_meta, save_environment};
use rigel_model::{Auth, CollectionMeta, Environment, Scripts, Variable};
use rmcp::ServiceExt;
use rmcp::model::{GetPromptRequestParams, ReadResourceRequestParams};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct Project {
    dir: tempfile::TempDir,
    root: PathBuf,
    api: MockServer,
}

/// A project with one collection and a `dev` environment that points at the mock API.
async fn project() -> Project {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/orders/duplicates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"duplicates": 0})))
        .mount(&api)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    let col = root.join("collections/orders");
    save_collection_meta(
        &col,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Orders".into(),
            format: rigel_model::FORMAT_VERSION,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    rigel_model::project::save_project(
        &root,
        &rigel_model::project::ProjectMeta {
            name: "Orders".into(),
            id: "validation-test".into(),
            environment: Some("dev".into()),
            ..Default::default()
        },
    )
    .unwrap();
    save_environment(
        &root,
        &Environment {
            color: Default::default(),
            name: "dev".into(),
            variables: vec![Variable {
                description: Default::default(),
                key: "base_url".into(),
                value: api.uri(),
                secret: false,
                enabled: true,
            }],
            hosts: Default::default(),
        },
    )
    .unwrap();
    Project { dir, root, api }
}

impl Project {
    fn collection(&self) -> PathBuf {
        self.root.join("collections/orders")
    }

    async fn connect(&self, client: TestClient, trusted: bool) -> Session {
        let mut cfg = McpConfig::with_defaults(vec![self.collection()]);
        cfg.cache_dir = self.dir.path().join("cache");
        cfg.data_dir = self.dir.path().join("data");
        cfg.user_policy = None;
        if trusted {
            cfg.trusted_roots = vec![self.root.clone()];
        }
        let (st, ct) = tokio::io::duplex(1 << 20);
        let server = RigelMcp::new(cfg);
        tokio::spawn(async move {
            if let Ok(s) = server.serve(st).await {
                let _ = s.waiting().await;
            }
        });
        Session {
            client: client.serve(ct).await.unwrap(),
            outputs: vec![],
        }
    }

    fn history(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("data/agent-history.jsonl")).unwrap()
    }
}

fn auto_test(req: &str) -> Value {
    json!({
        "folder": "protocol",
        "item": {
            "name": "No duplicate orders",
            "method": "GET",
            "url": "{{base_url}}/orders/duplicates",
            "scripts": {"tests": {"lang": "js", "code":
                "pm.test('no duplicates', () => pm.expect(pm.response.json().duplicates).to.equal(0));"}},
        },
        "validation": {
            "verifies": [req], "phase": "OQ", "risk": "high",
            "expected": "The service reports 0 duplicate order ids.",
        },
    })
}

fn manual_test(req: &str) -> Value {
    json!({
        "folder": "protocol",
        "name": "Dashboard shows yesterday's totals",
        "instructions": "1. Open the Finance dashboard.\n2. Compare the total with the report.\n",
        "validation": {"verifies": [req], "phase": "PQ", "expected": "Totals match to the cent."},
    })
}

fn tree_text(root: &Path) -> String {
    fn walk(p: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push(p.display().to_string());
            }
        }
    }
    let mut v = Vec::new();
    walk(root, &mut v);
    v.sort();
    v.join("\n")
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_builds_runs_and_verifies_a_protocol() {
    let p = project().await;
    let mut s = p.connect(TestClient { elicit: Some(true) }, true).await;

    // Requirements.
    let a = s
        .call_json(
            "add_requirement",
            json!({"text": "Orders never repeat an order_id.", "risk": "high", "source": "URS 4.1"}),
        )
        .await;
    assert_eq!(a["added"]["id"], "REQ-001");
    let b = s
        .call_json(
            "add_requirement",
            json!({"id": "REQ-002", "text": "The dashboard shows yesterday's totals.", "risk": "medium"}),
        )
        .await;
    assert_eq!(b["total"], 2);
    let (t, err) = s
        .call(
            "add_requirement",
            json!({"id": "REQ-002", "text": "again", "risk": "low"}),
        )
        .await;
    assert!(err && t.contains("already exists"), "{t}");
    let u = s
        .call_json(
            "update_requirement",
            json!({"id": "REQ-002", "source": "UAT 7"}),
        )
        .await;
    assert_eq!(u["updated"]["source"], "UAT 7");
    assert_eq!(
        s.call_json("list_requirements", json!({})).await["total"],
        2
    );

    // Before any test: both untested.
    let t0 = s.call_json("traceability", json!({})).await;
    assert_eq!(t0["clean"], false);
    assert_eq!(t0["problems_total"], 2);

    // Tests.
    let w = s.call_json("create_test_case", auto_test("REQ-001")).await;
    assert_eq!(w["written"], true);
    let w = s
        .call_json("create_test_case", manual_test("REQ-002"))
        .await;
    assert_eq!(w["manual"], true);
    assert!(
        w["paths"][0].as_str().unwrap().ends_with(".manual.toml"),
        "{w}"
    );
    assert_eq!(w["traceability"]["problems_total"], 0, "{w}");
    let t1 = s.call_json("traceability", json!({})).await;
    assert_eq!(t1["clean"], true, "{t1}");
    assert_eq!(t1["covered"], 2);
    assert_eq!(t1["rows"][0]["tests"].as_array().unwrap().len(), 1);
    // The files are valid for the validator.
    let v = s.call_json("validate", json!({})).await;
    assert!(
        !v.to_string().contains("\"level\":\"error\""),
        "validate: {v}"
    );
    // A manual step can be updated through update_item.
    let manual_path = w["collection_paths"][0].as_str().unwrap().to_owned();
    let (t, err) = s
        .call(
            "update_item",
            json!({"path": manual_path, "toml": "kind = \"manual\"\nname = \"Dashboard\"\ninstructions = \"1. Look.\"\n\n[validation]\nverifies = [\"REQ-002\"]\nphase = \"PQ\"\nexpected = \"ok\"\n"}),
        )
        .await;
    assert!(!err, "{t}");

    // Run (the test client approves).
    let r = s
        .call_json(
            "run_protocol",
            json!({"env": "dev", "tester": "Ada Lovelace"}),
        )
        .await;
    assert_eq!(r["verdict"], "incomplete", "{r}");
    assert_eq!(r["steps"]["pass"], 1, "{r}");
    assert_eq!(r["steps"]["pending_manual"], 1, "{r}");
    assert_eq!(r["dry_run"], true, "not a git repository: {r}");
    assert!(
        r["executed_via"]
            .as_str()
            .unwrap()
            .starts_with("mcp:test-agent 1.0 session ")
    );
    assert_eq!(r["pending_manual_steps"].as_array().unwrap().len(), 1);
    let ev_rel = r["evidence"].as_str().unwrap().to_owned();
    assert!(ev_rel.starts_with(".rigel/evidence/"), "{ev_rel}");
    let evidence = std::fs::read_to_string(p.root.join(&ev_rel).join("evidence.json")).unwrap();
    assert!(evidence.contains("\"executed_via\""), "{evidence}");
    assert!(evidence.contains("Ada Lovelace"));
    assert!(p.root.join(&ev_rel).join("SHA256SUMS").is_file());
    assert_eq!(
        p.api
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|q| q.url.path() == "/orders/duplicates")
            .count(),
        1
    );
    let log = p.history();
    assert!(
        log.contains("confirm: approved") && log.contains("run_protocol"),
        "{log}"
    );

    // Verify.
    let v = s
        .call_json("verify_evidence", json!({"evidence": ev_rel}))
        .await;
    assert_eq!(v["integrity"], "OK", "{v}");
    assert_eq!(v["result"], "OK", "the old field name still works: {v}");
    // Integrity is not the verdict: the run is a dry run with a pending step (RIGEL-AUDIT-060).
    assert_eq!(v["verdict"], "incomplete", "{v}");
    assert_eq!(v["dry_run"], true, "{v}");
    assert_eq!(v["fingerprint"], r["fingerprint"]);
    // Tamper: the check notices.
    let report = p.root.join(&ev_rel).join("report.html");
    let mut html = std::fs::read_to_string(&report).unwrap();
    html.push_str("<!-- edited -->");
    std::fs::write(&report, html).unwrap();
    let v = s
        .call_json("verify_evidence", json!({"evidence": ev_rel}))
        .await;
    assert_eq!(v["integrity"], "MISMATCH", "{v}");
    // An evidence path outside the project is refused.
    let (t, err) = s
        .call(
            "verify_evidence",
            json!({"evidence": p.dir.path().display().to_string()}),
        )
        .await;
    assert!(err && t.contains("inside the project"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals_write_nothing() {
    let p = project().await;
    let mut s = p.connect(TestClient { elicit: None }, true).await;
    s.call_json(
        "add_requirement",
        json!({"text": "Orders are unique.", "risk": "high"}),
    )
    .await;

    // Unknown requirement id, with a hint.
    let (t, err) = s.call("create_test_case", auto_test("REQ-404")).await;
    assert!(err && t.contains("REQ-404") && t.contains("REQ-001"), "{t}");
    // No validation links at all.
    let mut none = auto_test("REQ-001");
    none["validation"]["verifies"] = json!([]);
    assert!(s.call("create_test_case", none).await.1);
    // A bad phase.
    let mut bad = auto_test("REQ-001");
    bad["validation"]["phase"] = json!("XQ");
    assert!(s.call("create_test_case", bad).await.1);
    // A literal secret in an automated test, and in a manual step.
    let mut lit = auto_test("REQ-001");
    lit["item"]["headers"] = json!([
        {"key": "Authorization", "value": "Bearer sk-live-4eC39HqLyjWDarjtT1zdp7dcAAAA1234"}
    ]);
    let (t, err) = s.call("create_test_case", lit).await;
    assert!(err, "{t}");
    assert!(!t.contains("4eC39HqLyjWDarjtT1zdp7dc"), "{t}");
    let mut man = manual_test("REQ-001");
    man["instructions"] =
        json!("Log in with AKIAIOSFODNN7REALKEY and secret wJalrXUtnFEMI/K7MDENG/bPxRfiCYREALKEY.");
    let (t, err) = s.call("create_test_case", man).await;
    assert!(err && t.contains("credential"), "{t}");
    assert!(!t.contains("wJalrXUtnFEMI"), "{t}");
    // Nothing was written.
    let files = tree_text(&p.collection());
    assert!(!files.contains("protocol"), "{files}");
    // A credential in a requirement.
    let (_, err) = s
        .call(
            "add_requirement",
            json!({"text": "Use AKIAIOSFODNN7REALKEY for reads.", "risk": "low"}),
        )
        .await;
    assert!(err);
    assert_eq!(
        s.call_json("list_requirements", json!({})).await["total"],
        1
    );

    // A client that cannot be asked: refused, with the CLI command to use instead.
    let (t, err) = s
        .call("run_protocol", json!({"env": "dev", "tester": "Ada"}))
        .await;
    assert!(err && t.contains("rigel protocol run"), "{t}");
    assert!(p.history().contains("confirm: unavailable"));
}

#[tokio::test(flavor = "multi_thread")]
async fn run_protocol_needs_a_trusted_project_and_an_approval() {
    let p = project().await;
    let mut s = p.connect(TestClient { elicit: Some(true) }, false).await;
    let (t, err) = s
        .call("run_protocol", json!({"env": "dev", "tester": "Ada"}))
        .await;
    assert!(
        err && t.contains("trusted") && t.contains("rigel protocol run"),
        "{t}"
    );
    assert!(
        p.api.received_requests().await.unwrap().is_empty(),
        "nothing was sent"
    );

    // Declined by the human.
    let mut s = p
        .connect(
            TestClient {
                elicit: Some(false),
            },
            true,
        )
        .await;
    let (t, err) = s
        .call("run_protocol", json!({"env": "dev", "tester": "Ada"}))
        .await;
    assert!(err && t.contains("declined"), "{t}");
    assert!(!p.root.join(".rigel/evidence").exists());
    // Missing tester and unknown environment are refused before asking.
    let mut s = p.connect(TestClient { elicit: Some(true) }, true).await;
    assert!(
        s.call("run_protocol", json!({"env": "dev", "tester": " "}))
            .await
            .1
    );
    let (t, err) = s
        .call("run_protocol", json!({"env": "nope", "tester": "Ada"}))
        .await;
    assert!(err && t.contains("dev"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn create_item_accepts_manual_steps_and_the_guide_is_served() {
    let p = project().await;
    let mut s = p.connect(TestClient { elicit: None }, true).await;
    let w = s
        .call_json(
            "create_item",
            json!({"folder": "manual", "item": {
                "kind": "manual", "name": "Check the badge",
                "instructions": "1. Look at the badge.",
            }}),
        )
        .await;
    assert!(
        w["collection_paths"][0]
            .as_str()
            .unwrap()
            .ends_with("check-the-badge.manual.toml"),
        "{w}"
    );

    let r = s
        .client
        .read_resource(ReadResourceRequestParams::new("rigel://docs/validation"))
        .await
        .unwrap();
    assert!(serde_json::to_string(&r).unwrap().contains("evidence"));
    let g = s
        .client
        .get_prompt(
            GetPromptRequestParams::new("validation_guide").with_arguments(
                json!({"platform": "snowflake", "system": "orders warehouse"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    let text = serde_json::to_string(&g).unwrap();
    assert!(text.contains("api/v2/statements") && text.contains("orders warehouse"));
    assert!(
        s.client
            .get_prompt(
                GetPromptRequestParams::new("validation_guide")
                    .with_arguments(json!({"platform": "oracle"}).as_object().unwrap().clone()),
            )
            .await
            .is_err()
    );
}
