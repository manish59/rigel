mod common;

use common::{Fixture, SECRET, TestClient};
use serde_json::{Value, json};

fn no() -> TestClient {
    TestClient { elicit: None }
}

async fn received(f: &Fixture) -> usize {
    f.api.received_requests().await.unwrap().len()
}

#[tokio::test]
async fn lists_every_tool() {
    let f = Fixture::new().await;
    let s = f.connect(no()).await;
    let tools = s.client.list_tools(Default::default()).await.unwrap();
    let mut names: Vec<_> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "add_requirement",
            "coverage",
            "create_connection",
            "create_cross_test",
            "create_item",
            "create_project",
            "create_test_case",
            "delete_item",
            "describe_request",
            "get_response",
            "history",
            "list_collections",
            "list_environments",
            "list_requests",
            "list_requirements",
            "project_overview",
            "protocol_status",
            "prove",
            "render_report",
            "reset_fixtures",
            "run",
            "run_collection",
            "run_protocol",
            "run_request",
            "send_request",
            "set_env_var",
            "set_folder_order",
            "start_fixtures",
            "stop_fixtures",
            "summarize",
            "test_connection",
            "traceability",
            "update_item",
            "update_requirement",
            "validate",
            "validation_guide",
            "verify_change",
            "verify_evidence"
        ]
    );
}

#[tokio::test]
async fn discovery_tools() {
    let f = Fixture::new().await;
    let mut s = f.connect(no()).await;

    let v = s.call_json("list_collections", json!({})).await;
    assert_eq!(v["collections"][0]["name"], "Test API");
    assert_eq!(v["collections"][0]["requests"], 9);

    let v = s.call_json("list_requests", json!({})).await;
    let text = v.to_string();
    assert!(text.contains("items/list.req.toml"), "{text}");
    assert!(text.contains("\"method\":\"POST\""));

    let v = s.call_json("list_environments", json!({})).await;
    let dev = &v["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "dev")
        .unwrap();
    // `base_url` comes first (the fixture's environments carry it, ADR 0030).
    assert_eq!(dev["variables"][0]["key"], "base_url");
    assert_eq!(
        dev["variables"][1],
        json!({"key": "api_token", "secret": true})
    );
    assert_eq!(dev["variables"][2]["value"], "eu");

    // describe: references only, literal credentials masked.
    let v = s
        .call_json(
            "describe_request",
            json!({"path": "auth/me.req.toml", "env": "dev"}),
        )
        .await;
    assert_eq!(v["auth"]["token"], "{{api_token}}");
    assert_eq!(v["policy"]["decision"], "allow");
    let v = s
        .call_json("describe_request", json!({"name": "Literal creds"}))
        .await;
    let text = v.to_string();
    assert!(!text.contains("hunter2-literal-pw"), "{text}");
    assert!(!text.contains("literal-header-token-9876"), "{text}");
    assert!(text.contains("[REDACTED]"));

    let (t, err) = s.call("describe_request", json!({"name": "nope"})).await;
    assert!(err, "{t}");
}

#[tokio::test]
async fn run_request_is_compact_and_sliceable() {
    let f = Fixture::new().await;
    let mut s = f.connect(no()).await;
    let raw_len = common::big_items().to_string().len();

    let (text, err) = s
        .call(
            "run_request",
            json!({"path": "items/list.req.toml", "env": "dev"}),
        )
        .await;
    assert!(!err, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["status"], 200);
    assert_eq!(v["type"], "json");
    assert_eq!(v["shape"]["items"]["[]"], 200);
    assert_eq!(v["shape"]["items"]["e"]["id"], "int");
    assert!(v["size"].as_u64().unwrap() as usize >= raw_len);
    assert!(
        text.len() < raw_len / 10,
        "compact result {} vs raw {raw_len}",
        text.len()
    );
    assert!(
        serde_json::to_string(&v["shape"]).unwrap().len() <= 1024,
        "shape over budget"
    );
    let id = v["response_id"].as_str().unwrap().to_owned();

    let m = s
        .call_json(
            "get_response",
            json!({"response_id": id, "jsonpath": "$.items[3].email"}),
        )
        .await;
    assert_eq!(m["matches"], json!(["user3@example.com"]));
    let m = s
        .call_json(
            "get_response",
            json!({"response_id": id, "jsonpath": "$.items[*].id"}),
        )
        .await;
    assert_eq!(m["total_matches"], 200);
    let m = s
        .call_json(
            "get_response",
            json!({"response_id": id, "grep": "user199@"}),
        )
        .await;
    assert_eq!(m["total_matching_lines"], 1);
    let m = s
        .call_json("get_response", json!({"response_id": id, "range": "0+10"}))
        .await;
    assert_eq!(m["text"].as_str().unwrap().len(), 10);
    assert_eq!(m["total_size"].as_u64().unwrap() as usize, raw_len);
    let m = s
        .call_json("get_response", json!({"response_id": id, "headers": true}))
        .await;
    assert!(m.to_string().contains("content-type"));

    // exactly one selector, valid id, valid path
    assert!(s.call("get_response", json!({"response_id": id})).await.1);
    assert!(
        s.call(
            "get_response",
            json!({"response_id": "r999", "headers": true})
        )
        .await
        .1
    );
    assert!(
        s.call(
            "get_response",
            json!({"response_id": id, "jsonpath": "$.a[?(@.x)]"})
        )
        .await
        .1
    );
    assert!(
        s.call("get_response", json!({"response_id": id, "grep": "("}))
            .await
            .1
    );
}

#[tokio::test]
async fn small_text_html_and_errors() {
    let f = Fixture::new().await;
    let mut s = f.connect(no()).await;
    let v = s
        .call_json("run_request", json!({"name": "Failing call"}))
        .await;
    assert_eq!(v["status"], 500);
    assert_eq!(
        v["body"],
        json!({"error": "db down", "request_id": "abc"}).to_string()
    );
    let v = s
        .call_json("run_request", json!({"name": "Docs page"}))
        .await;
    assert_eq!(v["type"], "html");
    assert_eq!(v["title"], "Docs");
    assert!(v["text_head"].as_str().unwrap().contains("paragraph"));
    // Unknown env is a clean error.
    let (t, err) = s
        .call(
            "run_request",
            json!({"name": "Failing call", "env": "staging"}),
        )
        .await;
    assert!(err && t.contains("no environment"), "{t}");
}

#[tokio::test]
async fn secrets_never_reach_the_model() {
    let f = Fixture::new().await;
    let mut s = f.connect(no()).await;
    let basic_b64 = {
        use std::io::Write;
        let mut out = Vec::new();
        write!(out, "bob:hunter2-literal-pw").unwrap();
        // tiny base64 encoder (avoid a dependency)
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in out.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..4 {
                if i <= c.len() {
                    s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    };

    for (req, env) in [
        ("auth/me.req.toml", Some("dev")),
        ("auth/echo.req.toml", Some("dev")),
        ("auth/literal.req.toml", None),
    ] {
        let mut args = json!({"path": req});
        if let Some(e) = env {
            args["env"] = json!(e);
        }
        let v = s.call_json("run_request", args).await;
        let id = v["response_id"].as_str().unwrap().to_owned();
        // The hostile server echoed credentials into the body: pull it every way.
        for sel in [
            json!({"grep": "echo"}),
            json!({"grep": "."}),
            json!({"range": "0-100000"}),
            json!({"headers": true}),
        ] {
            let mut a = sel.clone();
            a["response_id"] = json!(id);
            s.call("get_response", a).await;
        }
        // Ranges that cut a secret in half.
        let g = s
            .call_json(
                "get_response",
                json!({"response_id": id, "grep": "echo auth"}),
            )
            .await;
        assert!(g["total_matching_lines"] == 1, "{g}");
    }
    // The echoed line is visible but the secret is masked.
    let v = s
        .call_json(
            "run_request",
            json!({"path": "auth/me.req.toml", "env": "dev"}),
        )
        .await;
    let id = v["response_id"].as_str().unwrap();
    let g = s
        .call_json(
            "get_response",
            json!({"response_id": id, "grep": "echo auth"}),
        )
        .await;
    assert!(g.to_string().contains("****"), "{g}");

    // Boundary: slice that starts mid-secret.
    let g = s
        .call_json(
            "get_response",
            json!({"response_id": id, "range": "0-100000"}),
        )
        .await;
    assert!(g["text"].as_str().unwrap().contains("****"), "{g}");
    let text = g["text"].as_str().unwrap();
    let at = text.find("****").unwrap();
    let g2 = s
        .call_json(
            "get_response",
            json!({"response_id": id, "range": format!("{}+30", at + 5)}),
        )
        .await;
    assert!(!g2["text"].as_str().unwrap().contains("SUPERSECRET"));

    s.call("history", json!({})).await;
    s.call("describe_request", json!({"name": "Echo", "env": "dev"}))
        .await;

    for o in &s.outputs {
        for needle in [
            SECRET,
            "SUPERSECRET",
            "hunter2-literal-pw",
            "literal-header-token-9876",
            basic_b64.as_str(),
        ] {
            assert!(!o.contains(needle), "leaked {needle:?} in: {o}");
        }
    }
    // The audit log is also clean.
    let log = std::fs::read_to_string(f.history_file()).unwrap();
    assert!(
        !log.contains("SUPERSECRET") && !log.contains("hunter2"),
        "{log}"
    );
}

#[tokio::test]
async fn secret_from_env_var_is_masked_too() {
    // Secret left blank in the file and supplied via RIGEL_SECRET_<KEY>.
    let f = Fixture::new().await;
    let env = rigel_model::Environment {
        color: Default::default(),
        name: "ci".into(),
        variables: vec![rigel_model::Variable {
            description: Default::default(),
            // Its own variable: `api_token` holds the fixture's secret for the other tests.
            key: "ci_token".into(),
            value: String::new(),
            secret: true,
            enabled: true,
        }],
        hosts: Default::default(),
    };
    f.add_env(env);
    common::expect_env("RIGEL_SECRET_CI_TOKEN", "from-env-VALUE-424242");
    let mut me = rigel_model::Request::new("Ci", "GET", "{{base_url}}/me");
    me.auth = rigel_model::Auth::Bearer {
        token: "{{ci_token}}".into(),
    };
    rigel_model::fs::save_request(&f.root.join("auth/ci.req.toml"), &me).unwrap();
    let mut s = f.connect(no()).await;
    let v = s
        .call_json(
            "run_request",
            json!({"path": "auth/ci.req.toml", "env": "ci"}),
        )
        .await;
    let id = v["response_id"].as_str().unwrap();
    s.call("get_response", json!({"response_id": id, "grep": "echo"}))
        .await;
    let reqs = f.api.received_requests().await.unwrap();
    assert!(
        reqs.iter().any(|r| r
            .headers
            .get("authorization")
            .is_some_and(|h| h.to_str().unwrap().contains("from-env-VALUE-424242"))),
        "the secret must still be sent to the API"
    );
    for o in &s.outputs {
        assert!(!o.contains("from-env-VALUE"), "{o}");
    }
}

#[tokio::test]
async fn policy_denials_and_limits() {
    let f = Fixture::new().await;
    f.write_policy(
        r#"
allowed_hosts = ["127.0.0.1", "localhost"]
rate_limit_per_minute = 4
max_response_bytes = 200
[denied_methods]
prod = ["DELETE", "POST", "PUT", "PATCH"]
"#,
    );
    let mut s = f.connect_writes(no()).await;

    // Denied method in prod: refused, nothing sent.
    let before = received(&f).await;
    let (t, err) = s
        .call(
            "run_request",
            json!({"path": "items/delete.req.toml", "env": "prod"}),
        )
        .await;
    assert!(err && t.contains("blocked by agent policy"), "{t}");
    assert_eq!(received(&f).await, before);
    // Same call in dev is fine.
    let (t, err) = s
        .call(
            "run_request",
            json!({"path": "items/delete.req.toml", "env": "dev"}),
        )
        .await;
    assert!(!err, "{t}");
    // describe_request previews the denial.
    let v = s
        .call_json(
            "describe_request",
            json!({"path": "items/create.req.toml", "env": "prod"}),
        )
        .await;
    assert!(
        v["policy"]["decision"]
            .as_str()
            .unwrap()
            .starts_with("deny"),
        "{v}"
    );

    // A vars override cannot redirect to another host.
    let (t, err) = s
        .call(
            "run_request",
            json!({"path": "items/list.req.toml", "vars": {"base_url": "http://example.org"}}),
        )
        .await;
    assert!(err && t.contains("not in allowed_hosts"), "{t}");

    // max_response_bytes caps what get_response returns.
    let v = s
        .call_json("run_request", json!({"path": "items/list.req.toml"}))
        .await;
    let id = v["response_id"].as_str().unwrap();
    let m = s
        .call_json(
            "get_response",
            json!({"response_id": id, "jsonpath": "$.items[*].email"}),
        )
        .await;
    assert_eq!(m["truncated"], true);
    assert!(m.to_string().len() < 400, "{m}");

    // Rate limit: dev delete (1) + list (1) + prod delete denied (0) = 2 used, 2 left.
    assert!(!s.call("run_request", json!({"name": "Me"})).await.1);
    assert!(!s.call("run_request", json!({"name": "Me"})).await.1);
    let (t, err) = s.call("run_request", json!({"name": "Me"})).await;
    assert!(err && t.contains("rate limit"), "{t}");

    // Everything above is in the audit log with its decision.
    let log = std::fs::read_to_string(f.history_file()).unwrap();
    assert!(log.contains("deny: method DELETE is denied"), "{log}");
    assert!(log.contains("not in allowed_hosts"));
    assert!(log.contains("rate limit"));
}

#[tokio::test]
async fn invalid_policy_fails_closed() {
    let f = Fixture::new().await;
    f.write_policy("allowd_hosts = []");
    let mut s = f.connect(no()).await;
    let before = received(&f).await;
    let (t, err) = s.call("run_request", json!({"name": "List items"})).await;
    assert!(err && t.contains("invalid policy"), "{t}");
    assert_eq!(received(&f).await, before);
}

#[tokio::test]
async fn default_policy_is_permissive_but_advises() {
    let f = Fixture::new().await;
    // A production write always asks, even with `--allow-agent-writes` (RIGEL-AUDIT-004):
    // the person approves it here.
    let mut s = f.connect_writes(TestClient { elicit: Some(true) }).await;
    let v = s
        .call_json(
            "run_request",
            json!({"path": "items/delete.req.toml", "env": "production"}),
        )
        .await;
    assert_eq!(v["status"], 204);
    assert!(v["advisory"].as_str().unwrap().contains("would"), "{v}");
    let v = s
        .call_json(
            "run_request",
            json!({"path": "items/delete.req.toml", "env": "dev"}),
        )
        .await;
    assert!(v.get("advisory").is_none());
}

#[tokio::test]
async fn confirm_rules_use_elicitation() {
    let policy = "[[confirm]]\nmethods = [\"POST\"]\n";
    // Approved by the human.
    let f = Fixture::new().await;
    f.write_policy(policy);
    let mut s = f.connect(TestClient { elicit: Some(true) }).await;
    let (t, err) = s.call("run_request", json!({"name": "Create item"})).await;
    assert!(!err, "{t}");
    assert_eq!(received(&f).await, 1);
    // A GET needs no confirmation.
    assert!(!s.call("run_request", json!({"name": "List items"})).await.1);
    let log = std::fs::read_to_string(f.history_file()).unwrap();
    assert!(log.contains("confirm: approved"), "{log}");

    // Declined.
    let f = Fixture::new().await;
    f.write_policy(policy);
    let mut s = f
        .connect(TestClient {
            elicit: Some(false),
        })
        .await;
    let (t, err) = s.call("run_request", json!({"name": "Create item"})).await;
    assert!(err && t.contains("declined"), "{t}");
    assert_eq!(received(&f).await, 0);

    // Client without elicitation support: refused.
    let f = Fixture::new().await;
    f.write_policy(policy);
    let mut s = f.connect(no()).await;
    let (t, err) = s.call("run_request", json!({"name": "Create item"})).await;
    assert!(err && t.contains("does not support elicitation"), "{t}");
    assert_eq!(received(&f).await, 0);
    let log = std::fs::read_to_string(f.history_file()).unwrap();
    assert!(log.contains("confirm: unavailable"), "{log}");
}

#[tokio::test]
async fn run_collection_reports_failures_only() {
    let f = Fixture::new().await;
    let mut s = f.connect(no()).await;
    let v = s
        .call_json("run_collection", json!({"folder": "checks", "env": "dev"}))
        .await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["requests"], 1);
    assert_eq!(v["tests"]["passed"], 1);
    assert_eq!(v["tests"]["failed"], 1);
    let fails = v["failures"].as_array().unwrap();
    assert_eq!(fails.len(), 1);
    assert_eq!(fails[0]["failed_tests"][0]["name"], "wants 201");
    assert!(v.to_string().len() < 800);
    // `<project> / <env>` (ADR 0030).
    let scope = v["scope"].as_str().unwrap();
    assert!(scope.ends_with(" / dev") && scope.len() > 6, "{scope}");

    // Policy applies to collection runs too.
    f.write_policy("[denied_methods]\n\"*\" = [\"GET\"]\n");
    let (t, err) = s.call("run_collection", json!({"folder": "checks"})).await;
    assert!(err && t.contains("blocked by agent policy"), "{t}");
    // A host allow-list no longer refuses scripted runs: scripts run and each
    // network send they cause is checked at send time.
    f.write_policy("allowed_hosts = [\"127.0.0.1\"]\n");
    let v = s
        .call_json("run_collection", json!({"folder": "checks"}))
        .await;
    assert_eq!(v["requests"], 1, "{v}");
    assert_eq!(v["tests"]["passed"], 1, "{v}");
    assert_eq!(v["policy_denials"], json!([]), "{v}");
}

#[tokio::test]
async fn history_tool_and_audit_log() {
    let f = Fixture::new().await;
    let mut s = f.connect(no()).await;
    s.call_json("run_request", json!({"name": "List items", "env": "dev"}))
        .await;
    s.call_json("list_requests", json!({})).await;
    let v = s.call_json("history", json!({"limit": 5})).await;
    let calls = v["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2, "{v}");
    assert_eq!(calls[0]["client"], "test-agent");
    assert!(calls[0]["client_version"].is_string(), "{v}");
    let sid = calls[0]["session"].as_str().unwrap();
    assert_eq!(sid.len(), 32, "{v}");
    assert_eq!(calls[1]["session"], sid);
    assert!(calls[0].get("agent").is_none(), "{v}");
    assert_eq!(calls[0]["tool"], "run_request");
    assert_eq!(calls[0]["status"], 200);
    assert_eq!(calls[0]["env"], "dev");
    assert_eq!(calls[0]["decision"], "allow");
    assert!(calls[0]["bytes_returned"].as_u64().unwrap() > 100);

    // The file is JSONL, one object per call, including the history call.
    let log = std::fs::read_to_string(f.history_file()).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2]["tool"], "history");
}

#[tokio::test]
async fn http_transport_requires_bearer_token() {
    let f = Fixture::new().await;
    let ct = tokio_util::sync::CancellationToken::new();
    const TOKEN: &str = "s3cret-token-0123456789abcdefghijk";
    let router = rigel_mcp::http_router(f.config(), TOKEN.into(), ct.clone());
    // A weak token protects nothing: that router refuses even its own token.
    let weak = rigel_mcp::http_router(f.config(), "s3cret-token".into(), ct.clone());
    let wl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let weak_addr = wl.local_addr().unwrap();
    let c3 = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(wl, weak)
            .with_graceful_shutdown(async move { c3.cancelled_owned().await })
            .await;
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let c2 = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(l, router)
            .with_graceful_shutdown(async move { c2.cancelled_owned().await })
            .await;
    });
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
    let post = |auth: Option<&str>| {
        let mut r = reqwest::Client::new()
            .post(format!("http://{addr}/mcp"))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(init);
        if let Some(a) = auth {
            r = r.header("authorization", a);
        }
        r.send()
    };
    assert_eq!(post(None).await.unwrap().status(), 401);
    assert_eq!(post(Some("Bearer wrong")).await.unwrap().status(), 401);
    let ok = post(Some(&format!("Bearer {TOKEN}"))).await.unwrap();
    assert!(ok.status().is_success(), "{}", ok.status());
    let weak = reqwest::Client::new()
        .post(format!("http://{weak_addr}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", "Bearer s3cret-token")
        .body(init)
        .send()
        .await
        .unwrap();
    assert_eq!(weak.status(), 401);
    ct.cancel();
}

#[tokio::test]
async fn untrusted_collection_runs_restricted_by_default() {
    let f = Fixture::new().await;
    let mut s = f.connect_untrusted(no()).await;
    let v = s
        .call_json("run_collection", json!({"folder": "checks", "env": "dev"}))
        .await;
    // The request is sent, but its test script never runs.
    assert_eq!(v["requests"], 1, "{v}");
    assert_eq!(v["tests"]["passed"], 0, "{v}");
    assert_eq!(v["tests"]["failed"], 0, "{v}");
    assert_eq!(v["incomplete"], true, "{v}");
    assert!(v["warnings"].to_string().contains("workspace not trusted"));
}

fn ref_env(f: &Fixture) {
    let env = rigel_model::Environment {
        color: Default::default(),
        name: "refs".into(),
        variables: vec![rigel_model::Variable {
            description: Default::default(),
            key: "api_token".into(),
            value: "env://RIGEL_MCP_REF_VALUE".into(),
            secret: true,
            enabled: true,
        }],
        hosts: Default::default(),
    };
    // References are not secret values, so saving keeps them.
    f.add_env(env);
}

#[tokio::test]
async fn resolved_secret_reference_is_sent_but_masked_in_output() {
    let f = Fixture::new().await;
    ref_env(&f);
    common::expect_env("RIGEL_MCP_REF_VALUE", "from-ref-VALUE-737373");
    let mut s = f.connect(no()).await;
    let v = s
        .call_json(
            "run_request",
            json!({"path": "auth/me.req.toml", "env": "refs"}),
        )
        .await;
    let id = v["response_id"].as_str().unwrap();
    s.call("get_response", json!({"response_id": id, "grep": "echo"}))
        .await;
    let reqs = f.api.received_requests().await.unwrap();
    assert!(
        reqs.iter().any(|r| r
            .headers
            .get("authorization")
            .is_some_and(|h| h.to_str().unwrap().contains("from-ref-VALUE-737373"))),
        "the resolved secret must be sent to the API"
    );
    for o in &s.outputs {
        assert!(!o.contains("from-ref-VALUE"), "{o}");
    }
}

#[tokio::test]
async fn untrusted_collection_refuses_secret_references() {
    let f = Fixture::new().await;
    ref_env(&f);
    common::expect_env("RIGEL_MCP_REF_VALUE", "from-ref-VALUE-737373");
    let mut s = f.connect_untrusted(no()).await;
    let (text, err) = s
        .call(
            "run_request",
            json!({"path": "auth/me.req.toml", "env": "refs"}),
        )
        .await;
    assert!(err, "{text}");
    assert!(
        text.contains("not trusted") && !text.contains("from-ref-VALUE"),
        "{text}"
    );
    assert_eq!(received(&f).await, 0, "nothing may be sent");
}

#[tokio::test]
async fn sessions_get_distinct_ids_and_history_scopes_to_the_session() {
    let f = Fixture::new().await;
    let mut a = f.connect(no()).await;
    let mut b = f.connect(no()).await;
    a.call_json("list_requests", json!({})).await;
    b.call_json("list_requests", json!({})).await;
    let mine = a.call_json("history", json!({})).await;
    let mine = mine["calls"].as_array().unwrap();
    assert_eq!(mine.len(), 1, "own session only: {mine:?}");
    let all = a.call_json("history", json!({"all_agents": true})).await;
    let all = all["calls"].as_array().unwrap();
    let sessions: std::collections::BTreeSet<_> =
        all.iter().map(|c| c["session"].as_str().unwrap()).collect();
    assert_eq!(sessions.len(), 2, "{all:?}");
}
