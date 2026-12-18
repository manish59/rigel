//! Integration tests for `serverInfo`, MCP tool profiles (`core`, `validation`, `all`),
//! `verify_change`, and GUI-safe user-scope `rigel mcp install` resolution.

mod common;

use common::{Fixture, TestClient};
use rigel_mcp::ToolProfile;
use rigel_mcp::install::{Client, Env, Scope, command_for_install, install_write_env};
use rigel_model::fs::save_request;
use rigel_model::{Request, Script, ScriptLang};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

fn no() -> TestClient {
    TestClient { elicit: None }
}

fn approve() -> TestClient {
    TestClient { elicit: Some(true) }
}

async fn tool_names_and_bytes(s: &common::Session) -> (Vec<String>, usize) {
    let tools = s.client.list_tools(Default::default()).await.unwrap().tools;
    let bytes = serde_json::to_string(&tools).unwrap().len();
    let mut names: Vec<String> = tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    (names, bytes)
}

#[tokio::test]
async fn server_info_reports_rigel_in_handshake_and_http_initialize() {
    let f = Fixture::new().await;
    let s = f.connect(no()).await;
    let info = s.client.peer_info().expect("server info after initialize");
    let si = info.server_info.as_ref().expect("server_info");
    assert_eq!(si.name, "rigel");
    assert_eq!(si.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(si.title.as_deref(), Some("Rigel"));

    // Verify raw JSON-RPC `initialize` response over streamable HTTP as well.
    let ct = tokio_util::sync::CancellationToken::new();
    const TOKEN: &str = "server-info-test-token-0123456789abcdef";
    let router = rigel_mcp::http_router(f.config(), TOKEN.into(), ct.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let c2 = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move { c2.cancelled_owned().await })
            .await;
    });

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(init)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let body = resp.text().await.unwrap();
    // Streamable HTTP may return SSE (`data: {...}`) with an empty priming event, or plain JSON.
    let json_payload = body
        .lines()
        .filter_map(|l| l.strip_prefix("data: ").or_else(|| l.strip_prefix("data:")))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(body.trim());
    let v: Value = serde_json::from_str(json_payload)
        .unwrap_or_else(|e| panic!("bad initialize response ({e}): {body}"));
    assert_eq!(v["result"]["serverInfo"]["name"], "rigel", "{v}");
    assert_eq!(v["result"]["serverInfo"]["title"], "Rigel", "{v}");
    assert_eq!(
        v["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION"),
        "{v}"
    );
    assert!(
        v["result"]["serverInfo"]["description"]
            .as_str()
            .is_some_and(|d| !d.is_empty()),
        "{v}"
    );
    ct.cancel();
}

#[tokio::test]
async fn tool_profiles_filter_list_and_guard_call_tool() {
    let f = Fixture::new().await;

    let mut core_cfg = f.config();
    core_cfg.profile = ToolProfile::Core;
    let mut core = f.connect_with(no(), core_cfg).await;

    let mut val_cfg = f.config();
    val_cfg.profile = ToolProfile::Validation;
    let mut val = f.connect_with(no(), val_cfg).await;

    let all_cfg = f.config();
    assert_eq!(all_cfg.profile, ToolProfile::All);
    let all = f.connect_with(no(), all_cfg).await;

    let (core_names, core_bytes) = tool_names_and_bytes(&core).await;
    let (val_names, val_bytes) = tool_names_and_bytes(&val).await;
    let (all_names, all_bytes) = tool_names_and_bytes(&all).await;

    println!(
        "tools/list sizes: core={} tools ({} bytes), validation={} tools ({} bytes), all={} tools ({} bytes)",
        core_names.len(),
        core_bytes,
        val_names.len(),
        val_bytes,
        all_names.len(),
        all_bytes
    );

    // Core has the essential 17 API/E2E tools including verify_change.
    assert_eq!(core_names.len(), 17, "{core_names:?}");
    assert!(core_names.contains(&"verify_change".to_owned()));
    assert!(core_names.contains(&"run_request".to_owned()));
    assert!(core_names.contains(&"prove".to_owned()));
    assert!(!core_names.contains(&"add_requirement".to_owned()));
    assert!(!core_names.contains(&"run_protocol".to_owned()));
    assert!(!core_names.contains(&"history".to_owned()));
    assert!(!core_names.contains(&"delete_item".to_owned()));

    // Validation is a strict superset of Core (+10 validation/report tools = 27).
    assert_eq!(val_names.len(), 27, "{val_names:?}");
    for t in &core_names {
        assert!(val_names.contains(t), "validation missing core tool {t}");
    }
    for t in [
        "validation_guide",
        "list_requirements",
        "add_requirement",
        "update_requirement",
        "create_test_case",
        "traceability",
        "run_protocol",
        "protocol_status",
        "verify_evidence",
        "render_report",
    ] {
        assert!(val_names.contains(&t.to_owned()), "validation missing {t}");
    }
    assert!(!val_names.contains(&"history".to_owned()));
    assert!(!val_names.contains(&"delete_item".to_owned()));
    assert!(!val_names.contains(&"start_fixtures".to_owned()));

    // All includes every tool (38 total) and Core cuts tools/list bytes significantly.
    assert_eq!(all_names.len(), 38, "{all_names:?}");
    for t in &val_names {
        assert!(all_names.contains(t), "all missing validation tool {t}");
    }
    assert!(
        core_bytes < all_bytes * 60 / 100,
        "expected core ({core_bytes}) to be much smaller than all ({all_bytes})"
    );

    // Calling a disabled tool returns a clear, actionable profile hint.
    let (msg, err) = core.call("add_requirement", json!({})).await;
    assert!(err, "{msg}");
    assert!(
        msg.contains("`core`") && msg.contains("--profile validation"),
        "{msg}"
    );

    let (msg, err) = core.call("history", json!({})).await;
    assert!(err, "{msg}");
    assert!(
        msg.contains("`core`") && msg.contains("--profile all"),
        "{msg}"
    );

    let (msg, err) = val.call("history", json!({})).await;
    assert!(err, "{msg}");
    assert!(
        msg.contains("`validation`") && msg.contains("--profile all"),
        "{msg}"
    );

    // Core tools themselves work in core profile.
    let v = core.call_json("list_collections", json!({})).await;
    assert_eq!(v["collections"][0]["name"], "Test API");
}

#[tokio::test]
async fn verify_change_runs_only_matched_items_and_enforces_write_and_policy_guards() {
    let f = Fixture::new().await;
    let mut s = f.connect(no()).await;

    // 1. No match: does not run anything blindly, lists available folders & requests.
    let v = s
        .call_json(
            "verify_change",
            json!({"paths": ["src/routes/nonexistent_widget.rs"]}),
        )
        .await;
    assert_eq!(v["matched"], false, "{v}");
    assert!(v["available_folders"].as_array().unwrap().len() >= 3, "{v}");
    assert!(
        !v["available_requests"].as_array().unwrap().is_empty(),
        "{v}"
    );
    assert_eq!(f.api.received_requests().await.unwrap().len(), 0);

    // 2. Read-only match (`pages/html.req.toml`): runs only that request without approval.
    let v = s
        .call_json(
            "verify_change",
            json!({"paths": ["src/components/html.tsx"]}),
        )
        .await;
    assert_eq!(v["matched"], true, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["matched_items"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["matched_items"][0]["path"], "pages/html.req.toml");
    assert_eq!(f.api.received_requests().await.unwrap().len(), 1);

    // 3. Match containing writes (`items/` has GET, POST, DELETE): without approval or
    //    `--allow-agent-writes`, write-approval guard refuses before sending!
    let (msg, err) = s
        .call("verify_change", json!({"paths": ["src/routes/items.rs"]}))
        .await;
    assert!(err, "expected write approval refusal: {msg}");
    assert!(msg.contains("--allow-agent-writes"), "{msg}");
    // Still only 1 request sent from step 2.
    assert_eq!(f.api.received_requests().await.unwrap().len(), 1);

    // 4. With human approval (elicitation), `items/` runs all 3 matched items and passes.
    let mut s_ok = f.connect(approve()).await;
    let v = s_ok
        .call_json(
            "verify_change",
            json!({"paths": ["src/routes/items.rs"], "env": "dev"}),
        )
        .await;
    assert_eq!(v["matched"], true, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["matched_items"].as_array().unwrap().len(), 3, "{v}");
    assert_eq!(v["matched_folders"], json!(["items"]));
    assert_eq!(v["run"]["steps"].as_array().unwrap().len(), 3, "{v}");

    // 5. Policy guard applies identically to `run`.
    f.write_policy("allowed_hosts = [\"only.other.example\"]\n");
    let (msg, err) = s_ok
        .call(
            "verify_change",
            json!({"paths": ["src/components/html.tsx"]}),
        )
        .await;
    assert!(err && msg.contains("blocked by agent policy"), "{msg}");
}

#[tokio::test]
async fn verify_change_with_prove_runs_when_trusted_and_skips_when_untrusted_or_prod() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/orders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .mount(&f.api)
        .await;
    let mut req = Request::new("List orders", "GET", "{{base_url}}/orders");
    req.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.test('status 200', () => pm.response.to.have.status(200));\
               pm.test('body ok', () => { if (pm.response.json().status !== 'ok') throw new Error('bad'); });"
            .into(),
    });
    save_request(&f.root.join("orders/list.req.toml"), &req).unwrap();

    // Trusted + non-prod + prove=true -> runs prove on matched folder `orders`.
    let mut trusted = f.connect(no()).await;
    let v = trusted
        .call_json(
            "verify_change",
            json!({"paths": ["src/routes/orders.rs"], "env": "dev", "prove": true}),
        )
        .await;
    assert_eq!(v["matched"], true, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["prove"]["ran"], true, "{v}");
    assert_eq!(v["prove"]["ok"], true, "{v}");
    assert_eq!(v["prove"]["targets"], json!(["orders"]));

    // Production environment -> run completes (read-only GET), prove skipped.
    let v_prod = trusted
        .call_json(
            "verify_change",
            json!({"paths": ["src/routes/orders.rs"], "env": "prod", "prove": true}),
        )
        .await;
    assert_eq!(v_prod["matched"], true, "{v_prod}");
    assert_eq!(v_prod["prove"]["ran"], false, "{v_prod}");
    assert_eq!(v_prod["prove"]["skipped"], true, "{v_prod}");
    assert!(
        v_prod["prove"]["reason"]
            .as_str()
            .unwrap()
            .contains("production"),
        "{v_prod}"
    );

    // Untrusted project -> run completes (restricted), prove skipped with clear reason.
    let mut untrusted = f.connect_untrusted(no()).await;
    let v_un = untrusted
        .call_json(
            "verify_change",
            json!({"paths": ["src/routes/orders.rs"], "env": "dev", "prove": true}),
        )
        .await;
    assert_eq!(v_un["matched"], true, "{v_un}");
    assert_eq!(v_un["prove"]["ran"], false, "{v_un}");
    assert_eq!(v_un["prove"]["skipped"], true, "{v_un}");
    assert!(
        v_un["prove"]["reason"]
            .as_str()
            .unwrap()
            .contains("--trust"),
        "{v_un}"
    );
}

#[test]
fn gui_user_scope_install_writes_absolute_path_and_project_scope_stays_portable() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("home");
    let proj = d.path().join("project");
    let local_bin = home.join(".local/bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let bin_name = if cfg!(windows) { "rigel.exe" } else { "rigel" };
    let exe = local_bin.join(bin_name);
    std::fs::write(&exe, "").unwrap();
    let env = Env::bare(&home);
    let args = vec!["mcp".to_owned()];

    for (client, key) in [
        (Client::Antigravity, "mcpServers"),
        (Client::Cursor, "mcpServers"),
        (Client::Vscode, "servers"),
    ] {
        // User scope resolves absolute path for GUI clients even without PATH.
        let cmd = command_for_install(client, Scope::User, Some(&exe), None, &env);
        assert_eq!(cmd, exe.to_str().unwrap());
        let written = install_write_env(client, Scope::User, &home, &env, &cmd, &args).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&written).unwrap()).unwrap();
        assert_eq!(v[key]["rigel"]["command"], exe.to_str().unwrap());

        // Project scope stays portable (`"rigel"`).
        let proj_cmd = command_for_install(client, Scope::Project, Some(&exe), None, &env);
        assert_eq!(proj_cmd, "rigel");
        let pwritten =
            install_write_env(client, Scope::Project, &proj, &env, &proj_cmd, &args).unwrap();
        let pv: Value = serde_json::from_str(&std::fs::read_to_string(&pwritten).unwrap()).unwrap();
        assert_eq!(pv[key]["rigel"]["command"], "rigel");
    }
}
