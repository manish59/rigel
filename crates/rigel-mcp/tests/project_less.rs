//! Project-less start (`create_project`, session switch), folder order, validation on
//! cross-service tests, phases in the traceability and the `validation_guide` tool.

mod common;

use common::{Session, TestClient};
use rigel_mcp::{McpConfig, RigelMcp};
use rmcp::ServiceExt;
use serde_json::{Value, json};

/// A server with no project, allowed to create one inside `root`.
async fn start(root: &std::path::Path, data: &std::path::Path) -> Session {
    let mut cfg = McpConfig::with_defaults(vec![]);
    cfg.cache_dir = data.join("cache");
    cfg.data_dir = data.join("data");
    cfg.user_policy = None;
    cfg.create_root = Some(root.to_owned());
    let (st, ct) = tokio::io::duplex(1 << 20);
    let server = RigelMcp::new(cfg);
    tokio::spawn(async move {
        if let Ok(s) = server.serve(st).await {
            let _ = s.waiting().await;
        }
    });
    Session {
        client: TestClient { elicit: None }.serve(ct).await.unwrap(),
        outputs: vec![],
    }
}

async fn tool_names(s: &Session) -> Vec<String> {
    let t = s.client.list_tools(Default::default()).await.unwrap();
    let mut n: Vec<String> = t.tools.iter().map(|t| t.name.to_string()).collect();
    n.sort();
    n
}

#[tokio::test(flavor = "multi_thread")]
async fn starts_without_a_project_then_creates_one_and_switches() {
    let d = tempfile::tempdir().unwrap();
    let work = d.path().join("repo");
    std::fs::create_dir_all(&work).unwrap();
    let aux = tempfile::tempdir().unwrap();
    let mut s = start(&work, aux.path()).await;

    assert_eq!(
        tool_names(&s).await,
        ["create_project", "validation_guide"],
        "only the tools that work without a project"
    );
    // Every other tool says what to do.
    for tool in ["project_overview", "add_requirement", "traceability", "run"] {
        let (t, err) = s.call(tool, json!({"text": "x", "risk": "low"})).await;
        assert!(
            err && t.contains("no Rigel project here yet: call create_project first"),
            "{tool}: {t}"
        );
    }
    // The guide is a read-only tool and works already.
    let g = s.call_json("validation_guide", json!({})).await;
    assert!(g["guide"].as_str().unwrap().contains("requirement"));
    let g = s
        .call_json(
            "validation_guide",
            json!({"platform": "postgres", "system": "orders"}),
        )
        .await;
    assert!(g["guide"].as_str().unwrap().contains("set_folder_order"));
    assert!(
        s.call("validation_guide", json!({"platform": "oracle"}))
            .await
            .1
    );

    // Outside the starting folder is refused, and nothing is written.
    for bad in ["../elsewhere", "a/../../x", "/etc/rigel-nope"] {
        let (t, err) = s.call("create_project", json!({"dir": bad})).await;
        assert!(err, "{bad}: {t}");
    }
    let (t, err) = s
        .call("create_project", json!({"base_url": "http://u:p@host"}))
        .await;
    assert!(err && t.contains("credentials"), "{t}");
    let (_, err) = s
        .call("create_project", json!({"base_url": "ftp://host"}))
        .await;
    assert!(err);
    assert!(!work.join("rigel-project.toml").exists());

    // Create inside the folder.
    let v = s
        .call_json(
            "create_project",
            json!({"dir": "qa", "base_url": "http://localhost:4000"}),
        )
        .await;
    assert_eq!(v["switched"], true, "{v}");
    let qa = work.join("qa");
    assert!(qa.join("rigel-project.toml").is_file());
    assert!(qa.join("collections/tests/rigel.toml").is_file());
    let agents = std::fs::read_to_string(qa.join("AGENTS.md")).unwrap();
    assert!(agents.contains("validation_guide") && agents.contains("create_project"));
    let local = std::fs::read_to_string(qa.join("environments/local.toml")).unwrap();
    assert!(local.contains("http://localhost:4000"), "{local}");

    // The same session now serves the project; create_project is gone.
    let names = tool_names(&s).await;
    assert!(names.contains(&"add_requirement".to_owned()));
    assert!(!names.contains(&"create_project".to_owned()));
    let a = s
        .call_json(
            "add_requirement",
            json!({"text": "Orders are unique.", "risk": "high"}),
        )
        .await;
    assert_eq!(a["added"]["id"], "REQ-001");
    assert!(qa.join("requirements.toml").is_file());
    let (t, err) = s.call("create_project", json!({"dir": "other"})).await;
    assert!(err && t.contains("already open"), "{t}");
    assert!(!work.join("other").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn create_project_refuses_an_existing_project() {
    let d = tempfile::tempdir().unwrap();
    let work = d.path().join("repo");
    std::fs::create_dir_all(work.join("sub")).unwrap();
    std::fs::write(work.join("rigel-project.toml"), "name = \"mine\"\n").unwrap();
    let aux = tempfile::tempdir().unwrap();
    let mut s = start(&work, aux.path()).await;
    for dir in [".", "sub"] {
        let (t, err) = s.call("create_project", json!({"dir": dir})).await;
        assert!(err && t.contains("already exists"), "{dir}: {t}");
    }
    assert_eq!(
        std::fs::read_to_string(work.join("rigel-project.toml")).unwrap(),
        "name = \"mine\"\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_order_cross_test_validation_and_phases() {
    let d = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let mut s = start(d.path(), aux.path()).await;
    s.call_json("create_project", json!({"name": "Shop"})).await;
    s.call_json(
        "add_requirement",
        json!({"text": "Orders reach the warehouse.", "risk": "high"}),
    )
    .await;

    // Cross test with validation, in a folder placed explicitly.
    let step = json!({"type": "http", "name": "place order", "method": "GET",
        "url": "{{base_url}}/orders", "expect_status": 200});
    let v = s
        .call_json(
            "create_cross_test",
            json!({
                "folder": "03-pq", "steps": [step],
                "validation": {"verifies": ["REQ-001"], "phase": "PQ", "expected": "Order is placed."},
                "folder_order": 3,
            }),
        )
        .await;
    assert_eq!(v["written"], true, "{v}");
    assert_eq!(v["traceability"]["problems_total"], 0, "{v}");
    // Unknown requirement: refused, nothing written.
    let (t, err) = s
        .call(
            "create_cross_test",
            json!({
                "folder": "bad", "steps": [step],
                "validation": {"verifies": ["REQ-9"], "phase": "OQ", "expected": "x"},
            }),
        )
        .await;
    assert!(err && t.contains("REQ-9"), "{t}");
    let col = d.path().join("collections/tests");
    assert!(!col.join("bad").exists());
    let item = std::fs::read_to_string(
        std::fs::read_dir(col.join("03-pq"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().ends_with(".req.toml"))
            .unwrap(),
    )
    .unwrap();
    assert!(
        item.contains("[validation]") && item.contains("PQ"),
        "{item}"
    );

    // create_test_case sets the folder order too; set_folder_order keeps other settings.
    let w = s
        .call_json(
            "create_test_case",
            json!({
                "folder": "01-iq", "folder_order": 1,
                "item": {"name": "Table exists", "method": "GET", "url": "{{base_url}}/t"},
                "validation": {"verifies": ["REQ-001"], "phase": "IQ", "expected": "Exists."},
            }),
        )
        .await;
    assert_eq!(w["folder_order"], 1, "{w}");
    let o = s
        .call_json("set_folder_order", json!({"folder": "02-oq", "order": 2}))
        .await;
    assert_eq!(o["file"], "collections/tests/02-oq/folder.toml");
    let (_, err) = s
        .call("set_folder_order", json!({"folder": "../x", "order": 2}))
        .await;
    assert!(err);
    // The loader (and so the protocol runner) sees IQ, OQ, PQ in order.
    let c = rigel_model::fs::load_collection(&col).unwrap();
    let names: Vec<(String, u32)> = c
        .root
        .items
        .iter()
        .filter_map(|i| match i {
            rigel_model::Item::Folder(f) => Some((f.path.clone(), f.seq)),
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        [
            ("01-iq".into(), 1),
            ("02-oq".into(), 2),
            ("03-pq".into(), 3)
        ]
    );

    // Traceability lists the phase of every test; the short reply keeps other problems out.
    let t: Value = s.call_json("traceability", json!({})).await;
    let phases: Vec<&str> = t["rows"][0]["test_details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["phase"].as_str().unwrap())
        .collect();
    assert!(phases.contains(&"IQ") && phases.contains(&"PQ"), "{t}");
    assert_eq!(t["tests_by_phase"]["IQ"], 1);
    s.call_json(
        "add_requirement",
        json!({"text": "Unrelated.", "risk": "low"}),
    )
    .await;
    let w = s
        .call_json(
            "create_test_case",
            json!({
                "folder": "02-oq",
                "item": {"name": "Order totals", "method": "GET", "url": "{{base_url}}/o"},
                "validation": {"verifies": ["REQ-001"], "phase": "OQ", "expected": "Right."},
            }),
        )
        .await;
    // REQ-002 is untested, but the reply is about this item only.
    assert_eq!(w["traceability"]["problems_total"], 1, "{w}");
    assert!(
        w["traceability"]["problems_for_this_item"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(w["traceability"].get("problems").is_none());
}
