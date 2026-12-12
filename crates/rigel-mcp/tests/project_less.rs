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

    // Every tool is listed, so a client that ignores list_changed still sees them.
    let all = tool_names(&s).await;
    assert!(
        all.contains(&"add_requirement".to_owned()) && all.contains(&"create_project".to_owned())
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
    assert_eq!(tool_names(&s).await, all);
    assert_eq!(v["trusted"], false);
    assert!(
        v["note"].as_str().unwrap().contains("--trust-project"),
        "{v}"
    );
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

async fn session_with(cfg: McpConfig) -> Session {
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

#[tokio::test(flavor = "multi_thread")]
async fn create_project_refuses_collections_home_and_half_states() {
    let d = tempfile::tempdir().unwrap();
    let work = d.path().join("repo");
    std::fs::create_dir_all(work.join("col/sub")).unwrap();
    std::fs::write(work.join("col/rigel.toml"), "name = \"c\"\nformat = 1\n").unwrap();
    let aux = tempfile::tempdir().unwrap();
    let mut s = start(&work, aux.path()).await;
    let (t, err) = s.call("create_project", json!({"dir": "col/sub"})).await;
    assert!(err && t.contains("collection"), "{t}");
    assert!(!work.join("col/sub/rigel-project.toml").exists());
    // The first collection's folder is checked before anything is written.
    std::fs::create_dir_all(work.join("p/collections/tests")).unwrap();
    std::fs::write(work.join("p/collections/tests/x.txt"), "x").unwrap();
    let (t, err) = s.call("create_project", json!({"dir": "p"})).await;
    assert!(err && t.contains("Nothing was created"), "{t}");
    assert!(!work.join("p/rigel-project.toml").exists());

    // A server without a creation folder (home or a filesystem root) says where to start.
    let mut cfg = McpConfig::with_defaults(vec![]);
    cfg.cache_dir = aux.path().join("c2");
    cfg.data_dir = aux.path().join("d2");
    cfg.user_policy = None;
    let mut s2 = session_with(cfg).await;
    let (t, err) = s2.call("create_project", json!({})).await;
    assert!(err && t.contains("inside the repository folder"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_without_a_collection_starts_and_explains() {
    let d = tempfile::tempdir().unwrap();
    let work = d.path().join("repo");
    std::fs::create_dir_all(&work).unwrap();
    let mut cfg = McpConfig::with_defaults(vec![]);
    cfg.cache_dir = d.path().join("c");
    cfg.data_dir = d.path().join("d");
    cfg.user_policy = None;
    cfg.project_root = Some(work.clone());
    let mut s = session_with(cfg).await;
    let (t, err) = s.call("project_overview", json!({})).await;
    assert!(
        err && t.contains("no collection yet") && t.contains("rigel new"),
        "{t}"
    );
    let (t, err) = s.call("create_project", json!({})).await;
    assert!(err && t.contains("already exists"), "{t}");
    assert!(!s.call("validation_guide", json!({})).await.1);
}

#[tokio::test(flavor = "multi_thread")]
async fn lane_c_order_validate_env_names_and_assertions() {
    let d = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let mut s = start(d.path(), aux.path()).await;
    s.call_json("create_project", json!({"name": "Shop"})).await;
    s.call_json(
        "add_requirement",
        json!({"text": "Orders are unique.", "risk": "high"}),
    )
    .await;

    let steps = json!([
        {"type": "http", "name": "PQ-01 order A", "url": "{{base_url}}/a",
         "save": [{"var": "a", "path": "id"}]},
        {"type": "http", "name": "PQ-02 order B", "url": "{{base_url}}/b",
         "expect": [{"path": "id", "not_equals_var": "a"}]},
        {"type": "http", "name": "plain", "url": "{{base_url}}/c"},
    ]);
    let v = s
        .call_json(
            "create_cross_test",
            json!({"folder": "pq", "steps": steps,
                "validation": {"verifies": ["REQ-001"], "phase": "PQ", "expected": "Unique."}}),
        )
        .await;
    assert_eq!(v["written"], true, "{v}");
    let col = d.path().join("collections/tests/pq");
    let mut files: Vec<String> = std::fs::read_dir(&col)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(
        files,
        [
            "03-plain.req.toml",
            "folder.toml",
            "pq-01-order-a.req.toml",
            "pq-02-order-b.req.toml"
        ]
    );
    let b = std::fs::read_to_string(col.join("pq-02-order-b.req.toml")).unwrap();
    assert!(b.contains("!= str(rigel.variables.get"), "{b}");

    let w = s
        .call_json(
            "create_test_case",
            json!({"folder": "pq", "name": "Check the dashboard", "instructions": "Look.",
                "validation": {"verifies": ["REQ-001"], "phase": "PQ", "expected": "Shown."}}),
        )
        .await;
    assert_eq!(w["seq"], 4, "{w}");
    let w2 = s
        .call_json(
            "create_test_case",
            json!({"folder": "pq", "name": "Early look", "instructions": "Look.", "seq": 0,
                "validation": {"verifies": ["REQ-001"], "phase": "PQ", "expected": "Shown."}}),
        )
        .await;
    assert_eq!(w2["seq"], 0);
    let c = rigel_model::fs::load_collection(&d.path().join("collections/tests")).unwrap();
    let order: Vec<String> = c
        .flatten()
        .iter()
        .map(|(_, i)| i.request.name.clone())
        .collect();
    assert_eq!(order.last().unwrap(), "Check the dashboard", "{order:?}");
    assert_eq!(order[0], "Early look", "{order:?}");

    s.call_json(
        "add_requirement",
        json!({"text": "Audit trail.", "risk": "high"}),
    )
    .await;
    s.call_json(
        "create_test_case",
        json!({"folder": "pq", "name": "Audit by eye", "instructions": "Look.",
            "validation": {"verifies": ["REQ-002"], "phase": "PQ", "expected": "Shown."}}),
    )
    .await;
    let r = s.call_json("validate", json!({})).await;
    assert!(r["warnings"].as_u64().unwrap() >= 1, "{r}");

    let o = s
        .call_json(
            "set_env_var",
            json!({"env": "qa", "key": "region", "value": "eu-west-1", "description": "AWS region"}),
        )
        .await;
    assert_eq!(o["created_environment"], true, "{o}");
    let t = std::fs::read_to_string(d.path().join("environments/qa.toml")).unwrap();
    assert!(t.contains("eu-west-1"), "{t}");
    for args in [
        json!({"env": "qa", "key": "api_token", "value": "x"}),
        json!({"env": "qa", "key": "note", "value": "ghp_x9Qm2LkR7vTn4YbZ1cWd8SeUf3HjA6PoGiXa"}),
        json!({"env": "prod", "key": "region", "value": "eu"}),
    ] {
        let (t, err) = s.call("set_env_var", args).await;
        assert!(err, "{t}");
        assert!(
            !t.contains("ghp_x9Qm2LkR7vTn4YbZ1cWd8SeUf3HjA6PoGiXa"),
            "{t}"
        );
    }
    let (t, _) = s
        .call(
            "set_env_var",
            json!({"env": "qa", "key": "db_password", "value": "x"}),
        )
        .await;
    assert!(
        t.contains("rigel secrets") && t.contains("RIGEL_SECRET_"),
        "{t}"
    );
    let ov = s.call_json("project_overview", json!({})).await;
    assert!(ov.to_string().contains("region"), "{ov}");

    let g = s.call_json("validation_guide", json!({})).await;
    let g = g["guide"].as_str().unwrap();
    for n in [
        "set_env_var",
        "--trust-project",
        "not_equals_var",
        "freezes",
    ] {
        assert!(g.contains(n), "{n}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn set_env_var_never_overwrites_other_environments_or_leaks() {
    let d = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let mut s = start(d.path(), aux.path()).await;
    s.call_json("create_project", json!({"name": "Shop"})).await;
    // eu.toml is an environment named "EU (live)", marked production by its colour.
    let eu = d.path().join("environments/eu.toml");
    let eu_text = "name = \"EU (live)\"\ncolor = \"red\"\n";
    std::fs::write(&eu, eu_text).unwrap();
    for env in ["eu", "EU (live)"] {
        let (t, err) = s
            .call(
                "set_env_var",
                json!({"env": env, "key": "region", "value": "eu"}),
            )
            .await;
        assert!(err && t.contains("production"), "{env}: {t}");
    }
    assert_eq!(std::fs::read_to_string(&eu).unwrap(), eu_text);
    // Credentials in values and secret-looking keys are refused.
    for args in [
        json!({"env": "qa", "key": "database_url", "value": "postgres://app:s3cr3tpw@db/orders"}),
        json!({"env": "qa", "key": "conn", "value": "host=db;password=hunter2"}),
        json!({"env": "qa", "key": "h", "value": "Bearer abcdef"}),
        json!({"env": "qa", "key": "signing_key", "value": "x"}),
    ] {
        let (t, err) = s.call("set_env_var", args).await;
        assert!(err, "{t}");
        assert!(!t.contains("s3cr3tpw") && !t.contains("hunter2"), "{t}");
    }
    let ok = s
        .call_json(
            "set_env_var",
            json!({"env": "qa", "key": "api_url", "value": "https://api.example.com/v1"}),
        )
        .await;
    assert_eq!(ok["created_environment"], true, "{ok}");
    assert!(ok["note"].as_str().unwrap().contains("rewritten"));
    // A disabled variable is reported.
    std::fs::write(
        d.path().join("environments/dev.toml"),
        "name = \"dev\"\n[[variables]]\nkey = \"x\"\nvalue = \"1\"\nenabled = false\n",
    )
    .unwrap();
    let r = s
        .call_json(
            "set_env_var",
            json!({"env": "dev", "key": "x", "value": "2"}),
        )
        .await;
    assert_eq!(r["enabled"], false, "{r}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn set_env_var_refuses_symlinks() {
    let d = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let mut s = start(d.path(), aux.path()).await;
    s.call_json("create_project", json!({"name": "Shop"})).await;
    let outside = aux.path().join("outside.toml");
    std::fs::write(&outside, "name = \"qa\"\n").unwrap();
    std::os::unix::fs::symlink(&outside, d.path().join("environments/qa.toml")).unwrap();
    let (t, err) = s
        .call(
            "set_env_var",
            json!({"env": "qa", "key": "region", "value": "eu"}),
        )
        .await;
    assert!(err && t.contains("symbolic link"), "{t}");
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "name = \"qa\"\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn step_names_stay_unique_and_seq_conflicts_warn() {
    let d = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let mut s = start(d.path(), aux.path()).await;
    s.call_json("create_project", json!({"name": "Shop"})).await;
    s.call_json("add_requirement", json!({"text": "X.", "risk": "low"}))
        .await;
    let steps = json!([
        {"type": "http", "name": "PQ-01 a", "url": "{{base_url}}/a"},
        {"type": "http", "name": "PQ-01 a", "url": "{{base_url}}/b"},
        {"type": "http", "name": "Get 200 response", "url": "{{base_url}}/c",
         "expect": [{"path": "x", "not_equals": 1}]},
    ]);
    let v = s
        .call_json(
            "create_cross_test",
            json!({"folder": "u", "steps": steps,
                "validation": {"verifies": ["REQ-001"], "phase": "OQ", "expected": "x"}}),
        )
        .await;
    assert_eq!(v["written"], true, "{v}");
    let mut files: Vec<String> = std::fs::read_dir(d.path().join("collections/tests/u"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(
        files,
        [
            "03-get-200-response.req.toml",
            "folder.toml",
            "pq-01-a-2.req.toml",
            "pq-01-a.req.toml"
        ]
    );
    let c = std::fs::read_to_string(
        d.path()
            .join("collections/tests/u/03-get-200-response.req.toml"),
    )
    .unwrap();
    assert!(c.contains("got is not None and got != 1"), "{c}");
    // `seq` in the item text wins over the argument, with a warning.
    let w = s
        .call_json(
            "create_test_case",
            json!({"folder": "u", "seq": 9,
                "toml": "seq = 7\nname = \"T\"\nmethod = \"GET\"\nurl = \"{{base_url}}/t\"\n",
                "validation": {"verifies": ["REQ-001"], "phase": "OQ", "expected": "x"}}),
        )
        .await;
    assert_eq!(w["seq"], 7, "{w}");
    assert!(w["warning"].as_str().unwrap().contains("seq = 7"), "{w}");
}
