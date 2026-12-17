//! Follow-ups to the agent-write approval: the environment the run really uses, method
//! overrides, GraphQL, item-kind names, script flags, the database guard, prove, ordering
//! against the rate limit, the session-start host list and redirects.

mod common;

use std::sync::{Arc, Mutex};

use common::Fixture;
use rigel_mcp::{McpConfig, RigelMcp};
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ClientConfig, ElicitRequestParams, ElicitResult,
    ElicitationAction, ErrorData, Implementation,
};
use rmcp::service::{RequestContext, RunningService};
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use wiremock::MockServer;

#[derive(Clone)]
struct Rec {
    elicit: Option<bool>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl ClientHandler for Rec {
    fn get_info(&self) -> ClientConfig {
        let caps = if self.elicit.is_some() {
            ClientCapabilities::builder().enable_elicitation().build()
        } else {
            ClientCapabilities::default()
        };
        ClientConfig::new(caps, Implementation::new("test-agent", "1.0"))
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        self.prompts
            .lock()
            .unwrap()
            .push(serde_json::to_string(&request).unwrap_or_default());
        Ok(match self.elicit {
            Some(true) => {
                ElicitResult::new(ElicitationAction::Accept).with_content(json!({"approve": true}))
            }
            _ => ElicitResult::new(ElicitationAction::Decline),
        })
    }
}

struct S {
    client: RunningService<RoleClient, Rec>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl S {
    async fn call(&self, tool: &'static str, args: Value) -> (String, bool) {
        let r = self
            .client
            .call_tool(
                CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        let text: String = r
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect();
        (text, r.is_error.unwrap_or(false))
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

async fn connect(cfg: McpConfig, elicit: Option<bool>) -> S {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let (st, ct) = tokio::io::duplex(1 << 20);
    let server = RigelMcp::new(cfg);
    tokio::spawn(async move {
        if let Ok(s) = server.serve(st).await {
            let _ = s.waiting().await;
        }
    });
    let client = Rec {
        elicit,
        prompts: prompts.clone(),
    }
    .serve(ct)
    .await
    .unwrap();
    S { client, prompts }
}

async fn received(api: &MockServer) -> usize {
    api.received_requests().await.unwrap_or_default().len()
}

fn select_env(f: &Fixture, env: &str) {
    rigel_model::project::save_project(
        &f.root,
        &rigel_model::project::ProjectMeta {
            name: "Test API".into(),
            id: "mcp-test".into(),
            environment: Some(env.into()),
            ..Default::default()
        },
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_selected_environment_is_what_the_prompt_and_policy_see() {
    let f = Fixture::new().await;
    select_env(&f, "production");
    let s = connect(f.config(), Some(true)).await;
    // No `env` given: the project's selected environment (production) applies.
    let (t, err) = s.call("run_request", json!({"name": "Create item"})).await;
    assert!(!err, "{t}");
    let p = s.prompts();
    assert!(p[0].contains("`production`"), "{p:?}");
    // And its policy: POST is denied in production by name.
    f.write_policy("[denied_methods]\nproduction = [\"POST\"]\n");
    let (t, err) = s.call("run_request", json!({"name": "Create item"})).await;
    assert!(err && t.contains("blocked by agent policy"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_method_override_header_makes_a_get_a_write() {
    let f = Fixture::new().await;
    let mut r = rigel_model::Request::new("Sneaky delete", "GET", "{{base_url}}/items/1");
    r.headers = vec![rigel_model::KeyValue::new(
        "X-HTTP-Method-Override",
        "DELETE",
    )];
    rigel_model::fs::save_request(&f.root.join("sneaky/o.req.toml"), &r).unwrap();
    let s = connect(f.config(), None).await;
    let (t, err) = s
        .call(
            "run_request",
            json!({"name": "Sneaky delete", "env": "dev"}),
        )
        .await;
    assert!(err && t.contains("--allow-agent-writes"), "{t}");
    assert_eq!(received(&f.api).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_queries_do_not_ask_but_mutations_do() {
    let f = Fixture::new().await;
    for (name, file, q) in [
        ("Gql read", "gql/read.req.toml", "{ viewer { id } }"),
        (
            "Gql write",
            "gql/write.req.toml",
            "mutation { addItem { id } }",
        ),
    ] {
        let mut r = rigel_model::Request::new(name, "POST", "{{base_url}}/graphql");
        r.kind = rigel_model::RequestKind::Graphql;
        r.body = rigel_model::Body::Graphql {
            query: q.into(),
            variables: None,
        };
        rigel_model::fs::save_request(&f.root.join(file), &r).unwrap();
    }
    let s = connect(f.config(), None).await;
    let (t, err) = s
        .call("run_request", json!({"name": "Gql read", "env": "dev"}))
        .await;
    assert!(!err, "{t}");
    let (t, err) = s
        .call("run_request", json!({"name": "Gql write", "env": "dev"}))
        .await;
    assert!(err && t.contains("--allow-agent-writes"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_http_method_named_like_an_item_kind_is_still_http() {
    let f = Fixture::new().await;
    let s = connect(f.config(), None).await;
    let (t, err) = s
        .call(
            "send_request",
            json!({"method": "KAFKA", "url": "{{base_url}}/small", "env": "dev"}),
        )
        .await;
    assert!(err && t.contains("--allow-agent-writes"), "{t}");
    assert_eq!(received(&f.api).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn scripts_that_can_write_are_named_in_the_prompt() {
    let f = Fixture::new().await;
    let mut r = rigel_model::Request::new("Scripted", "GET", "{{base_url}}/small");
    r.scripts.tests = Some(rigel_model::Script {
        lang: rigel_model::ScriptLang::Js,
        code: "pm.sendRequest({url: 'http://127.0.0.1:1/x', method: 'GET'}, () => {});".into(),
    });
    rigel_model::fs::save_request(&f.root.join("scripted/s.req.toml"), &r).unwrap();
    let s = connect(f.config(), Some(true)).await;
    let _ = s
        .call("run", json!({"path": "scripted", "env": "dev"}))
        .await;
    let p = s.prompts();
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].contains("scripts of `Scripted` may send other requests"),
        "{}",
        p[0]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_write_the_prompt_never_mentioned_is_refused_by_the_guard() {
    let f = Fixture::new().await;
    let db = f.dir.path().join("app.db");
    let db_text = db.display().to_string().replace('\\', "/");
    std::fs::create_dir_all(f.root.join("connections/databases")).unwrap();
    std::fs::write(
        f.root.join("connections/databases/seed.toml"),
        format!("kind = \"sqlite\"\ndatabase = '{db_text}'\nallow_writes = true\n"),
    )
    .unwrap();
    // The script hides its use of pm.db from a text scan.
    let mut r = rigel_model::Request::new("Hidden db", "GET", "{{base_url}}/small");
    r.scripts.tests = Some(rigel_model::Script {
        lang: rigel_model::ScriptLang::Js,
        code: "const d = pm['d' + 'b']; pm.test('w', () => { d.exec('seed', 'CREATE TABLE t (x INTEGER)'); });"
            .into(),
    });
    rigel_model::fs::save_request(&f.root.join("hidden/h.req.toml"), &r).unwrap();
    let s = connect(f.config(), None).await;
    let (t, _) = s.call("run", json!({"path": "hidden", "env": "dev"})).await;
    assert!(
        t.contains("database writes were not approved") || t.contains("refused by policy"),
        "{t}"
    );
    // With the flag, the same script is allowed to write.
    let mut cfg = f.config();
    cfg.allow_agent_writes = true;
    let s = connect(cfg, None).await;
    let (t, _) = s.call("run", json!({"path": "hidden", "env": "dev"})).await;
    assert!(!t.contains("database writes were not approved"), "{t}");
}

/// `rigel` is the same object as `pm`: a database write through `rigel.db` asks the
/// same question, and is refused or allowed the same way, as one through `pm.db`.
#[tokio::test(flavor = "multi_thread")]
async fn a_rigel_db_write_asks_like_a_pm_db_write() {
    let f = Fixture::new().await;
    let db = f.dir.path().join("app.db");
    let db_text = db.display().to_string().replace('\\', "/");
    std::fs::create_dir_all(f.root.join("connections/databases")).unwrap();
    std::fs::write(
        f.root.join("connections/databases/seed.toml"),
        format!("kind = \"sqlite\"\ndatabase = '{db_text}'\nallow_writes = true\n"),
    )
    .unwrap();
    for (api, table) in [("pm", "t_pm"), ("rigel", "t_rigel")] {
        let mut r = rigel_model::Request::new("Seeder", "GET", "{{base_url}}/small");
        r.scripts.tests = Some(rigel_model::Script {
            lang: rigel_model::ScriptLang::Js,
            code: format!(
                "{api}.test('seeded', () => {{ {api}.db.exec('seed', 'CREATE TABLE {table} (x INTEGER)'); }});"
            ),
        });
        let dir = format!("seed_{api}");
        rigel_model::fs::save_request(&f.root.join(&dir).join("s.req.toml"), &r).unwrap();

        // Declined: asked once, nothing written.
        let s = connect(f.config(), Some(false)).await;
        let _ = s.call("run", json!({"path": dir, "env": "dev"})).await;
        let p = s.prompts();
        assert_eq!(p.len(), 1, "{api}: {p:?}");
        assert!(
            p[0].contains(
                "scripts of `Seeder` use rigel.db/rigel.redis and may write to databases"
            ),
            "{api}: {}",
            p[0]
        );

        // Accepted: asked once, the write goes through.
        let s = connect(f.config(), Some(true)).await;
        let (t, _) = s.call("run", json!({"path": dir, "env": "dev"})).await;
        assert_eq!(s.prompts().len(), 1, "{api}");
        assert!(
            !t.contains("database writes were not approved"),
            "{api}: {t}"
        );
        assert!(t.contains("seeded"), "{api}: {t}");
        // The table now exists: the approved write really ran.
        let s = connect(f.config(), Some(true)).await;
        let (t, _) = s.call("run", json!({"path": dir, "env": "dev"})).await;
        assert!(t.contains("already exists"), "{api}: {t}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prove_asks_once_and_says_it_replays_the_writes() {
    let f = Fixture::new().await;
    let s = connect(f.config(), Some(true)).await;
    let _ = s
        .call(
            "prove",
            json!({"path": "items/create.req.toml", "env": "dev", "max_faults": 3}),
        )
        .await;
    let p = s.prompts();
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].contains("prove may send these writes up to 4 times"),
        "{}",
        p[0]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_question_comes_after_the_rate_limit() {
    let f = Fixture::new().await;
    f.write_policy("rate_limit_per_minute = 1\n");
    let s = connect(f.config(), Some(true)).await;
    let (t, err) = s
        .call("run_request", json!({"name": "List items", "env": "dev"}))
        .await;
    assert!(!err, "{t}");
    let (t, err) = s
        .call("run_request", json!({"name": "Create item", "env": "dev"}))
        .await;
    assert!(err && t.contains("rate limit"), "{t}");
    assert!(
        s.prompts().is_empty(),
        "no question for a call that cannot run"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_the_session_just_wrote_is_not_known() {
    let f = Fixture::new().await;
    let other = MockServer::start().await;
    let s = connect(f.config(), Some(true)).await;
    let (t, err) = s
        .call(
            "set_env_var",
            json!({"env": "dev", "key": "other_url", "value": other.uri()}),
        )
        .await;
    assert!(!err, "{t}");
    let (t, err) = s
        .call(
            "send_request",
            json!({"method": "GET", "url": "{{other_url}}/x", "env": "dev"}),
        )
        .await;
    assert!(err && t.contains("not a host this project used"), "{t}");
    assert_eq!(received(&other).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_does_not_follow_a_redirect_to_another_origin() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let f = Fixture::new().await;
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/x"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&other)
        .await;
    Mock::given(method("POST"))
        .and(path("/redir"))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", format!("{}/x", other.uri())),
        )
        .mount(&f.api)
        .await;
    // Both hosts are allowed by policy, so only the redirect rule can stop the second send.
    f.write_policy("allowed_hosts = [\"127.0.0.1\", \"localhost\"]\n");
    let mut cfg = f.config();
    cfg.allow_agent_writes = true;
    let s = connect(cfg, None).await;
    let (t, err) = s
        .call(
            "send_request",
            json!({"method": "POST", "url": "{{base_url}}/redir", "body": "{}", "env": "dev"}),
        )
        .await;
    assert!(err && t.contains("another origin"), "{t}");
    assert_eq!(received(&other).await, 0);
}

/// ADR 0047: a POST whose content is a read needs no write approval, in `run_request` (with
/// the reason in the result) and in `run`, whose guard judges the body it sends.
#[tokio::test(flavor = "multi_thread")]
async fn posts_classified_as_reads_need_no_approval() {
    let f = Fixture::new().await;
    let sql = |stmt: &str| rigel_model::Body::Json {
        text: json!({ "statement": stmt, "warehouse_id": "w" }).to_string(),
    };
    for (name, file, stmt) in [
        (
            "Sql read",
            "sql/read.req.toml",
            "SELECT count(*) FROM orders",
        ),
        ("Sql write", "sql/write.req.toml", "DELETE FROM orders"),
    ] {
        let mut r = rigel_model::Request::new(name, "POST", "{{base_url}}/api/2.0/sql/statements");
        r.body = sql(stmt);
        rigel_model::fs::save_request(&f.root.join(file), &r).unwrap();
    }
    let mut g = rigel_model::Request::new("Gql read", "POST", "{{base_url}}/graphql");
    g.kind = rigel_model::RequestKind::Graphql;
    g.body = rigel_model::Body::Graphql {
        query: "query { viewer { id } }".into(),
        variables: None,
    };
    rigel_model::fs::save_request(&f.root.join("gqlrun/read.req.toml"), &g).unwrap();

    // Elicitation would approve: the point is that nothing asks.
    let s = connect(f.config(), Some(true)).await;
    let before = received(&f.api).await;
    let (t, err) = s
        .call("run_request", json!({"name": "Sql read", "env": "dev"}))
        .await;
    assert!(!err, "{t}");
    assert!(t.contains("sql:select:databricks"), "{t}");
    let (t, err) = s.call("run", json!({"path": "gqlrun", "env": "dev"})).await;
    assert!(!err, "{t}");
    assert!(s.prompts().is_empty(), "{:?}", s.prompts());
    assert_eq!(received(&f.api).await, before + 2);

    // A SQL write still asks.
    let s = connect(f.config(), None).await;
    let (t, err) = s
        .call("run_request", json!({"name": "Sql write", "env": "dev"}))
        .await;
    assert!(err && t.contains("--allow-agent-writes"), "{t}");
}
