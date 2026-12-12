//! The authoring loop over MCP: overview, create/update items, cross-service tests,
//! validate and run (wiremock for HTTP, SQLite for the database). No secret value may ever
//! appear in a tool result.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{Fixture, SECRET, TestClient};
use rigel_model::{Environment, Variable};
use rmcp::model::ReadResourceRequestParams;
use serde_json::{Value, json};

/// A credential-named literal in an environment file (the validator flags it; no tool may
/// echo it).
const ENV_LITERAL: &str = "pw-literal-7f3a9c2e1d";

fn no() -> TestClient {
    TestClient { elicit: None }
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// SQLite `orders` table with row 201 (the id the mock API returns), a read-only `app`
/// connection, a Kafka and a Redis connection, and a credential-named literal in `dev`.
async fn project(f: &Fixture) {
    let db = f.dir.path().join("app.db");
    let db = db.display().to_string().replace('\\', "/");
    write(
        &f.root,
        "connections/databases/seed.toml",
        &format!("kind = \"sqlite\"\ndatabase = '{db}'\nallow_writes = true\n"),
    );
    write(
        &f.root,
        "connections/databases/app.toml",
        &format!("kind = \"sqlite\"\ndatabase = '{db}'\n"),
    );
    write(
        &f.root,
        "connections/databases/cache.toml",
        "kind = \"redis\"\nhost = \"127.0.0.1\"\nport = 1\n",
    );
    write(
        &f.root,
        "connections/messaging/events.toml",
        "kind = \"kafka\"\nbrokers = \"127.0.0.1:1\"\n",
    );
    let hub = rigel_hubs::DbHub::new(
        f.root.clone(),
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
    std::fs::remove_file(f.root.join("connections/databases/seed.toml")).unwrap();
    f.add_env(Environment {
        name: "dev".into(),
        color: None,
        variables: vec![
            Variable {
                key: "api_token".into(),
                secret: true,
                ..Default::default()
            },
            Variable {
                key: "region".into(),
                value: "eu".into(),
                ..Default::default()
            },
            Variable {
                key: "db_password".into(),
                value: ENV_LITERAL.into(),
                ..Default::default()
            },
        ],
        hosts: Default::default(),
    });
}

fn assert_blind(outputs: &[String]) {
    for o in outputs {
        assert!(!o.contains(SECRET), "secret in output: {o}");
        assert!(!o.contains(ENV_LITERAL), "env literal in output: {o}");
        assert!(
            !o.contains("hunter2-literal-pw"),
            "literal auth in output: {o}"
        );
        assert!(
            !o.contains("literal-header-token-9876"),
            "literal header in output: {o}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn overview_names_only() {
    let f = Fixture::new().await;
    project(&f).await;
    let mut s = f.connect(no()).await;
    let v = s.call_json("project_overview", json!({})).await;
    let dev = v["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "dev")
        .unwrap();
    assert!(
        dev["variables"]
            .as_array()
            .unwrap()
            .contains(&json!("base_url"))
    );
    assert_eq!(dev["secret_variables"], json!(["api_token"]));
    let prod = v["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "prod")
        .unwrap();
    assert_eq!(prod["production"], true);
    let conns = v["connections"].to_string();
    assert!(
        conns.contains("\"name\":\"app\"") && conns.contains("\"kind\":\"sqlite\""),
        "{conns}"
    );
    assert!(conns.contains("\"family\":\"messaging\""), "{conns}");
    // No hosts or database paths, only names and kinds.
    assert!(!conns.contains("app.db"), "{conns}");
    let items = v["collections"][0]["items"].to_string();
    assert!(items.contains("items/create.req.toml"), "{items}");
    assert_eq!(v["collections"][0]["served"], true);
    assert_eq!(v["guide"], "rigel://docs/file-format");
    // No variable value at all, not even a plain one.
    assert!(!v.to_string().contains("\"eu\""), "{v}");
    assert_blind(&s.outputs);
}

#[tokio::test(flavor = "multi_thread")]
async fn create_and_update_items_are_validated_and_guarded() {
    let f = Fixture::new().await;
    project(&f).await;
    let mut s = f.connect(no()).await;

    let ok = "name = \"Order status\"\nkind = \"db\"\n\n[db]\nconnection = \"app\"\nsql = \"SELECT status FROM orders WHERE id = ?\"\nparams = [\"{{order_id}}\"]\n";
    let v = s
        .call_json("create_item", json!({"folder": "checks/db", "toml": ok}))
        .await;
    assert_eq!(v["written"], true, "{v}");
    assert_eq!(v["paths"], json!(["checks/db/order-status.req.toml"]));
    assert!(f.root.join("checks/db/order-status.req.toml").is_file());
    // `order_id` is set by no step and no environment: reported, not blocking.
    assert!(
        v["problems"].to_string().contains("missing-variable"),
        "{v}"
    );

    // Same path again: refused, update_item is the way.
    let (t, err) = s
        .call("create_item", json!({"folder": "checks/db", "toml": ok}))
        .await;
    assert!(err && t.contains("update_item"), "{t}");

    // A literal secret is refused and nothing is written.
    let secret_item = format!(
        "name = \"Leaky\"\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/me\"\n[auth]\ntype = \"bearer\"\ntoken = \"{SECRET}\"\n"
    );
    let (t, err) = s
        .call(
            "create_item",
            json!({"folder": "checks", "toml": secret_item}),
        )
        .await;
    assert!(err, "{t}");
    assert!(t.contains("\"code\":\"secret\""), "{t}");
    assert!(!f.root.join("checks/leaky.req.toml").exists());

    // `{{variable}}` in SQL and an unknown key: refused with file:line and a hint.
    let bad = "name = \"Bad\"\nkind = \"db\"\n[db]\nconnection = \"app\"\nsql = \"SELECT * FROM orders WHERE id = {{order_id}}\"\nquery = \"x\"\n";
    let (t, err) = s
        .call("create_item", json!({"folder": "checks", "toml": bad}))
        .await;
    assert!(err, "{t}");
    let v: Value = serde_json::from_str(&t).unwrap();
    let text = v.to_string();
    assert!(
        text.contains("sql-variable") && text.contains("unknown-key"),
        "{text}"
    );
    assert!(text.contains("\"line\":5"), "{text}");
    assert!(!f.root.join("checks/bad.req.toml").exists());

    // Paths stay inside the collection.
    for folder in ["../outside", "a/../../x", ".rigel", "environments"] {
        let (t, err) = s
            .call("create_item", json!({"folder": folder, "toml": ok}))
            .await;
        assert!(err, "{folder}: {t}");
    }
    assert!(!f.dir.path().join("outside").exists());

    // JSON input with the same keys.
    let v = s
        .call_json(
            "create_item",
            json!({"folder": "checks", "item": {"name": "Ping", "method": "GET", "url": "{{base_url}}/small"}}),
        )
        .await;
    assert_eq!(v["paths"], json!(["checks/ping.req.toml"]), "{v}");

    // update_item replaces an existing item, validated the same way.
    let v = s
        .call_json(
            "update_item",
            json!({"path": "checks/ping.req.toml", "toml": "name = \"Ping\"\nmethod = \"HEAD\"\nurl = \"{{base_url}}/small\"\n"}),
        )
        .await;
    assert_eq!(v["written"], true);
    let text = std::fs::read_to_string(f.root.join("checks/ping.req.toml")).unwrap();
    assert!(text.contains("HEAD"));
    let (t, err) = s
        .call(
            "update_item",
            json!({"path": "checks/nope.req.toml", "toml": ok}),
        )
        .await;
    assert!(err && t.contains("create_item"), "{t}");
    let (t, err) = s
        .call("update_item", json!({"path": "../rigel.toml", "toml": ok}))
        .await;
    assert!(err, "{t}");
    assert_blind(&s.outputs);
}

#[tokio::test(flavor = "multi_thread")]
async fn validate_tool_reports_without_values() {
    let f = Fixture::new().await;
    project(&f).await;
    let mut s = f.connect(no()).await;
    let v = s.call_json("validate", json!({})).await;
    let problems = v["problems"].as_array().unwrap();
    // The fixture's literal credentials and the environment literal are reported by place.
    assert!(
        problems
            .iter()
            .any(|p| p["code"] == "secret" && p["file"] == "auth/literal.req.toml"),
        "{v}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p["code"] == "secret" && p["file"] == "environments/dev.toml"),
        "{v}"
    );
    let one = s
        .call_json("validate", json!({"path": "items/list.req.toml"}))
        .await;
    assert_eq!(one["files"], 1);
    let (t, err) = s.call("validate", json!({"path": "../.."})).await;
    assert!(err, "{t}");
    assert_blind(&s.outputs);
}

#[tokio::test(flavor = "multi_thread")]
async fn cross_test_round_trip_against_wiremock_and_sqlite() {
    let f = Fixture::new().await;
    project(&f).await;
    let mut s = f.connect_writes(no()).await;
    let spec = json!({
        "folder": "flows/create-item",
        "name": "Create item -> DB row",
        "steps": [
            {"type": "http", "name": "Create item", "method": "POST", "url": "{{base_url}}/items",
             "json": {"name": "x"}, "expect_status": 201,
             "save": [{"var": "order_id", "path": "id"}]},
            {"type": "db", "name": "Order row", "connection": "app",
             "sql": "SELECT status, total FROM orders WHERE id = ?", "params": ["{{order_id}}"],
             "expect_rows": 1,
             "expect": [{"path": "status", "equals": "NEW"}, {"path": "total", "equals": 42}],
             "save": [{"var": "status", "path": "status"}]}
        ]
    });
    let v = s.call_json("create_cross_test", spec).await;
    assert_eq!(v["written"], true, "{v}");
    assert_eq!(
        v["paths"],
        json!([
            "flows/create-item/01-create-item.req.toml",
            "flows/create-item/02-order-row.req.toml",
            "flows/create-item/folder.toml"
        ])
    );
    assert!(v.get("unset_variables").is_none(), "{v}");
    let step2 =
        std::fs::read_to_string(f.root.join("flows/create-item/02-order-row.req.toml")).unwrap();
    assert!(
        step2.contains("lang = \"python\"") && step2.contains("params = [\"{{order_id}}\"]"),
        "{step2}"
    );

    // The generated files validate cleanly.
    let v = s
        .call_json("validate", json!({"path": "flows/create-item"}))
        .await;
    assert_eq!(v["errors"], 0, "{v}");

    // And run: the HTTP step saves the id, the db step binds it and checks the row.
    let v = s
        .call_json("run", json!({"path": "flows/create-item", "env": "dev"}))
        .await;
    assert_eq!(v["ok"], true, "{v:#}");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "{v:#}");
    assert_eq!(steps[0]["status"], 201);
    assert!(
        steps[0]["sent"]
            .as_str()
            .unwrap()
            .starts_with("POST http://"),
        "{v:#}"
    );
    assert_eq!(steps[1]["tests"]["failed"], 0, "{v:#}");
    assert!(steps[1]["tests"]["passed"].as_u64().unwrap() >= 3, "{v:#}");
    assert!(
        steps[1]["timeline"].to_string().contains("\"kind\":\"db\""),
        "{v:#}"
    );

    // Untrusted (no `--trust`): no scripts and no database or broker access.
    let mut u = f.connect_untrusted_writes(no()).await;
    let v = u
        .call_json("run", json!({"path": "flows/create-item", "env": "dev"}))
        .await;
    assert_eq!(v["ok"], false, "{v:#}");
    assert_eq!(v["incomplete"], true, "{v:#}");
    assert!(
        !v["steps"][1]["timeline"]
            .to_string()
            .contains("\"ok\":true"),
        "{v:#}"
    );
    assert_blind(&u.outputs);

    // A failing expectation names the assertion.
    let spec = json!({
        "folder": "flows/wrong",
        "steps": [
            {"type": "http", "name": "Create item", "method": "POST", "url": "{{base_url}}/items",
             "expect_status": 201, "save": [{"var": "order_id", "path": "id"}]},
            {"type": "db", "name": "Order row", "connection": "app",
             "sql": "SELECT status FROM orders WHERE id = ?", "params": ["{{order_id}}"],
             "expect": [{"path": "status", "equals": "SHIPPED"}]}
        ]
    });
    s.call_json("create_cross_test", spec).await;
    let v = s
        .call_json("run", json!({"path": "flows/wrong", "env": "dev"}))
        .await;
    assert_eq!(v["ok"], false);
    let failed = v["steps"][1]["failed"].to_string();
    assert!(
        failed.contains("SHIPPED") && failed.contains("NEW"),
        "{v:#}"
    );

    // Message and Redis steps are written (and checked) too; values must be saved first.
    let spec = json!({
        "folder": "flows/events",
        "steps": [
            {"type": "message", "name": "Order event", "source": "kafka:order-events",
             "connection": "events", "match": {"json_path": "$.order_id", "equals": "{{order_id}}"}},
            {"type": "redis", "name": "Cache", "connection": "cache", "key": "order:{{order_id}}",
             "expect": [{"contains": "NEW"}]}
        ]
    });
    let v = s.call_json("create_cross_test", spec).await;
    assert_eq!(v["written"], true, "{v}");
    assert!(v["unset_variables"].to_string().contains("order_id"), "{v}");
    let ev = std::fs::read_to_string(f.root.join("flows/events/01-order-event.req.toml")).unwrap();
    assert!(
        ev.contains("rigel.messages.listen(\"kafka:order-events\")"),
        "{ev}"
    );
    assert!(ev.contains("from = \"earliest\""), "{ev}");
    let v = s
        .call_json("validate", json!({"path": "flows/events"}))
        .await;
    // `order_id` is saved by flows/create-item: run values count project-wide.
    assert_eq!(v["errors"], 0, "{v}");
    assert_eq!(v["files"], 3, "{v}");

    // Existing folders are not overwritten.
    let (t, err) = s
        .call(
            "create_cross_test",
            json!({"folder": "flows/events", "steps": [{"type": "http", "name": "x", "url": "{{base_url}}"}]}),
        )
        .await;
    assert!(err && t.contains("already exists"), "{t}");
    assert_blind(&s.outputs);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_guide_is_a_resource_and_a_prompt() {
    let f = Fixture::new().await;
    let s = f.connect(no()).await;
    let list = s.client.list_resources(Default::default()).await.unwrap();
    assert_eq!(list.resources[0].uri, "rigel://docs/file-format");
    let r = s
        .client
        .read_resource(ReadResourceRequestParams::new("rigel://docs/file-format"))
        .await
        .unwrap();
    let text = serde_json::to_string(&r).unwrap();
    assert!(text.contains("cross-service"), "{text}");
    let prompts = s.client.list_prompts(Default::default()).await.unwrap();
    let names: Vec<_> = prompts.prompts.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["write_rigel_tests", "validation_guide"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn summarize_prove_and_coverage_check_the_tests_themselves() {
    let f = Fixture::new().await;
    project(&f).await;
    let mut s = f.connect_writes(no()).await;
    let spec = json!({
        "folder": "flows/proven",
        "name": "Create item -> DB row",
        "steps": [
            {"type": "http", "name": "Create item", "method": "POST", "url": "{{base_url}}/items",
             "json": {"name": "x"}, "expect_status": 201,
             "save": [{"var": "order_id", "path": "id"}]},
            {"type": "db", "name": "Order row", "connection": "app",
             "sql": "SELECT status FROM orders WHERE id = ?", "params": ["{{order_id}}"],
             "expect_rows": 1, "expect": [{"path": "status", "equals": "NEW"}]}
        ]
    });
    let v = s.call_json("create_cross_test", spec).await;
    assert_eq!(v["written"], true, "{v}");
    assert!(
        v["summary"].to_string().contains("HTTP status is 201"),
        "{v:#}"
    );
    // A step that checks nothing.
    write(
        &f.root,
        "flows/proven/03-list.req.toml",
        "name = \"List\"\nseq = 3\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n",
    );

    let v = s
        .call_json("summarize", json!({"path": "flows/proven"}))
        .await;
    let text = v["summary"].to_string();
    assert!(
        text.contains("reads orders on app where id = {{order_id}}"),
        "{v:#}"
    );
    assert!(text.contains("no check"), "{v:#}");
    assert_eq!(v["steps_without_check"], 1, "{v:#}");

    let v = s
        .call_json("prove", json!({"path": "flows/proven", "env": "dev"}))
        .await;
    assert_eq!(v["baseline_ok"], true, "{v:#}");
    let cannot = v["cannot_fail"].to_string();
    assert!(cannot.contains("“List”"), "{v:#}");
    assert!(!cannot.contains("“Order row”"), "{v:#}");
    assert_eq!(v["ok"], false, "{v:#}");

    let v = s.call_json("coverage", json!({})).await;
    assert!(
        v["tables"].to_string().contains("\"name\":\"orders\""),
        "{v:#}"
    );
    assert_blind(&s.outputs);

    // Untrusted projects cannot be proven (their scripts do not run).
    let mut u = f.connect_untrusted(no()).await;
    let (text, err) = u
        .call("prove", json!({"path": "flows/proven", "env": "dev"}))
        .await;
    assert!(err && text.contains("--trust"), "{text}");
}
