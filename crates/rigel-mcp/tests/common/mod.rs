#![allow(dead_code)]
//! Shared fixtures: a collection on disk, a wiremock API and an in-process
//! MCP client session.

use std::path::{Path, PathBuf};

use rigel_mcp::{McpConfig, RigelMcp};
use rigel_model::fs::{save_collection_meta, save_environment, save_request};
use rigel_model::{
    Auth, Body, CollectionMeta, Environment, KeyValue, Request, Script, ScriptLang, Scripts,
    Variable,
};
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ClientConfig, ElicitRequestParams, ElicitResult,
    ElicitationAction, ErrorData, Implementation,
};
use rmcp::service::{RequestContext, RunningService};
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const SECRET: &str = "sk-live-SUPERSECRET123456";

/// Test MCP client; `elicit = Some(approve)` advertises elicitation.
#[derive(Clone)]
pub struct TestClient {
    pub elicit: Option<bool>,
}

impl ClientHandler for TestClient {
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
        _request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        Ok(match self.elicit {
            Some(true) => {
                ElicitResult::new(ElicitationAction::Accept).with_content(json!({"approve": true}))
            }
            _ => ElicitResult::new(ElicitationAction::Decline),
        })
    }
}

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub api: MockServer,
}

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn var(key: &str, value: &str, secret: bool) -> Variable {
    Variable {
        description: Default::default(),
        key: key.into(),
        value: value.into(),
        secret,
        enabled: true,
    }
}

pub fn big_items() -> Value {
    let items: Vec<Value> = (0..200)
        .map(|i| {
            json!({
                "id": i,
                "email": format!("user{i}@example.com"),
                "name": format!("User Number {i}"),
                "tags": ["a", "b", "c"],
                "profile": {"age": 20 + i % 40, "city": "Springfield", "score": 1.5}
            })
        })
        .collect();
    json!({"items": items, "next": null, "total": 200})
}

/// Every process variable the tests in this crate read, set once before the first fixture
/// starts. Tests never call `set_var` themselves: another test thread may be reading the
/// environment at that moment (RIGEL-AUDIT-064). Every value is distinct per key.
const PRESET_ENV: &[(&str, &str)] = &[
    ("RIGEL_SECRET_API_TOKEN", SECRET),
    ("RIGEL_SECRET_CI_TOKEN", "from-env-VALUE-424242"),
    ("RIGEL_MCP_REF_VALUE", "from-ref-VALUE-737373"),
    ("RIGEL_SECRET_REDIR_KEY", "REDIR-SECRET-abcdef"),
    ("RIGEL_SECRET_REDIR2_KEY", "REDIR2-SECRET-abcdef"),
    ("RIGEL_SECRET_NESTED_KEY", "NESTED-SECRET-zz9"),
    ("RIGEL_SECRET_PHP_KEY", "abc/def/ghi/SLASHSECRET"),
    ("RIGEL_SECRET_MINTED", "ORIGINAL-VALUE-0001"),
    ("RIGEL_SECRET_ORDERS_DB_PASSWORD_072A", SECRET),
    ("RIGEL_SECRET_ORDERS_DB_PASSWORD_072B", SECRET),
    ("RIGEL_SECRET_ORDERS_DB_PASSWORD_072C", SECRET),
    ("RIGEL_SECRET_ORDERS_DB_PASSWORD_018", SECRET),
    ("RIGEL_SECRET_ORDERS_DB_PASSWORD_077", SECRET),
    ("RIGEL_SECRET_ORDERS_DB_PASSWORD_082", SECRET),
    (
        "RIGEL_SECRET_ORDERS_DB_URL_077",
        "postgres://app@db.example.invalid:5432/orders",
    ),
    // A project's own `.rigel/policy.toml` applies (RIGEL-AUDIT-101 tests); no fixture has
    // one unless a test writes it.
    ("RIGEL_TRUST_POLICY_FILES", "1"),
];

/// Set [`PRESET_ENV`] once. Every test reaches this through [`Fixture::new`] before it
/// starts servers or threads of its own; the `Once` holds the other test threads at the
/// same point until it is done.
pub fn preset_env() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for (k, v) in PRESET_ENV {
            // SAFETY: the only write to the environment in these tests, made while every
            // other test thread waits on this `Once` before touching servers or clients.
            unsafe { std::env::set_var(k, v) };
        }
    });
}

/// Check that `key` holds `val` from [`PRESET_ENV`] (a test that needs a new variable adds
/// it there instead of calling `set_var`).
#[allow(dead_code)]
pub fn expect_env(key: &str, val: &str) {
    preset_env();
    assert_eq!(
        std::env::var(key).as_deref(),
        Ok(val),
        "add {key} to PRESET_ENV in tests/common/mod.rs"
    );
}

impl Fixture {
    pub async fn new() -> Self {
        // The fixture's secret variable is blanked on disk; supply the value
        // the way real users do, so environment auth really carries it.
        preset_env();
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(big_items()))
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path("/small"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .mount(&api)
            .await;
        // Echoes the Authorization and X-Api-Key it received (hostile API).
        for p in ["/me", "/echo"] {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(move |r: &wiremock::Request| {
                    let auth = r
                        .headers
                        .get("authorization")
                        .map(|v| v.to_str().unwrap_or("").to_owned())
                        .unwrap_or_default();
                    let key = r
                        .headers
                        .get("x-api-key")
                        .map(|v| v.to_str().unwrap_or("").to_owned())
                        .unwrap_or_default();
                    let mut body = String::new();
                    for i in 0..60 {
                        body.push_str(&format!("line {i} filler filler filler filler\n"));
                        if i == 30 {
                            body.push_str(&format!("echo auth={auth} key={key}\n"));
                        }
                    }
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "text/plain")
                        .insert_header("set-cookie", format!("sid={key}; Path=/"))
                        .set_body_string(body)
                })
                .mount(&api)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/items"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 201})))
            .mount(&api)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/items/1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path("/html"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                format!(
                    "<html><head><title>Docs</title></head><body>{}</body></html>",
                    "<p>paragraph of documentation text</p>\n".repeat(80)
                ),
                "text/html",
            ))
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path("/fail"))
            .respond_with(
                ResponseTemplate::new(500)
                    .set_body_json(json!({"error": "db down", "request_id": "abc"})),
            )
            .mount(&api)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("col");
        save_collection_meta(
            &root,
            &CollectionMeta {
                network: Default::default(),
                git: Default::default(),
                name: "Test API".into(),
                format: rigel_model::FORMAT_VERSION,
                description: None,
                auth: Auth::None,
                scripts: Scripts::default(),
            },
        )
        .unwrap();
        // The collection is its own project (ADR 0030); `dev` is selected, so calls that
        // name no environment use it.
        rigel_model::project::save_project(
            &root,
            &rigel_model::project::ProjectMeta {
                name: "Test API".into(),
                id: "mcp-test".into(),
                environment: Some("dev".into()),
                ..Default::default()
            },
        )
        .unwrap();
        for env in ["dev", "prod", "production"] {
            save_environment(
                &root,
                &Environment {
                    color: Default::default(),
                    name: env.into(),
                    variables: vec![
                        var("base_url", &api.uri(), false),
                        var("api_token", SECRET, true),
                        var("region", "eu", false),
                    ],
                    hosts: Default::default(),
                },
            )
            .unwrap();
        }
        let save = |rel: &str, r: Request| save_request(&root.join(rel), &r).unwrap();
        save(
            "items/list.req.toml",
            Request::new("List items", "GET", "{{base_url}}/items"),
        );
        let mut create = Request::new("Create item", "POST", "{{base_url}}/items");
        create.body = Body::Json {
            text: "{\"name\":\"x\"}".into(),
        };
        save("items/create.req.toml", create);
        save(
            "items/delete.req.toml",
            Request::new("Delete item", "DELETE", "{{base_url}}/items/1"),
        );
        let mut me = Request::new("Me", "GET", "{{base_url}}/me");
        me.auth = Auth::Bearer {
            token: "{{api_token}}".into(),
        };
        save("auth/me.req.toml", me);
        let mut echo = Request::new("Echo", "GET", "{{base_url}}/echo");
        echo.headers = vec![KeyValue::new("X-Api-Key", "{{api_token}}")];
        save("auth/echo.req.toml", echo);
        let mut lit = Request::new("Literal creds", "GET", "{{base_url}}/echo");
        lit.auth = Auth::Basic {
            username: "bob".into(),
            password: "hunter2-literal-pw".into(),
        };
        lit.headers = vec![KeyValue::new("X-Auth-Token", "literal-header-token-9876")];
        save("auth/literal.req.toml", lit);
        save(
            "pages/html.req.toml",
            Request::new("Docs page", "GET", "{{base_url}}/html"),
        );
        save(
            "pages/fail.req.toml",
            Request::new("Failing call", "GET", "{{base_url}}/fail"),
        );
        let mut chk = Request::new("Status check", "GET", "{{base_url}}/small");
        chk.scripts.tests = js(
            "pm.test('wants 201', () => pm.response.to.have.status(201));\
             pm.test('is ok', () => pm.response.to.have.status(200));",
        );
        save("checks/status.req.toml", chk);

        Fixture { dir, root, api }
    }

    /// Save `env` in the fixture's project, with `base_url` pointing at the mock API unless
    /// it sets its own.
    pub fn add_env(&self, mut env: Environment) {
        if !env.variables.iter().any(|v| v.key == "base_url") {
            env.variables.push(var("base_url", &self.api.uri(), false));
        }
        save_environment(&self.root, &env).unwrap();
    }

    pub fn config(&self) -> McpConfig {
        let mut cfg = McpConfig::with_defaults(vec![self.root.clone()]);
        cfg.cache_dir = self.dir.path().join("cache");
        cfg.data_dir = self.dir.path().join("data");
        cfg.user_policy = None;
        cfg.trusted_roots = vec![self.root.clone()];
        cfg
    }

    pub fn write_policy(&self, text: &str) {
        let p = self.root.join(".rigel/agent-policy.toml");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    pub fn history_file(&self) -> PathBuf {
        self.dir.path().join("data/agent-history.jsonl")
    }

    pub async fn connect(&self, client: TestClient) -> Session {
        self.connect_with(client, self.config()).await
    }

    /// Connect with `--allow-agent-writes` set (the person allowed data-changing actions).
    pub async fn connect_writes(&self, client: TestClient) -> Session {
        let mut cfg = self.config();
        cfg.allow_agent_writes = true;
        self.connect_with(client, cfg).await
    }

    /// Connect with the default (untrusted) collection roots.
    pub async fn connect_untrusted(&self, client: TestClient) -> Session {
        let mut cfg = self.config();
        cfg.trusted_roots.clear();
        self.connect_with(client, cfg).await
    }

    /// Untrusted roots, with `--allow-agent-writes` set.
    pub async fn connect_untrusted_writes(&self, client: TestClient) -> Session {
        let mut cfg = self.config();
        cfg.trusted_roots.clear();
        cfg.allow_agent_writes = true;
        self.connect_with(client, cfg).await
    }

    pub async fn connect_with(&self, client: TestClient, cfg: McpConfig) -> Session {
        let (st, ct) = tokio::io::duplex(1 << 20);
        let server = RigelMcp::new(cfg);
        tokio::spawn(async move {
            if let Ok(s) = server.serve(st).await {
                let _ = s.waiting().await;
            }
        });
        let c = client.serve(ct).await.unwrap();
        Session {
            client: c,
            outputs: vec![],
        }
    }
}

/// A connected client that records everything the "model" saw.
pub struct Session {
    pub client: RunningService<RoleClient, TestClient>,
    pub outputs: Vec<String>,
}

impl Session {
    /// Call a tool; returns (text, is_error).
    pub async fn call(&mut self, tool: &'static str, args: Value) -> (String, bool) {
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
        self.outputs.push(text.clone());
        (text, r.is_error.unwrap_or(false))
    }

    pub async fn call_json(&mut self, tool: &'static str, args: Value) -> Value {
        let (t, err) = self.call(tool, args).await;
        let v: Value = serde_json::from_str(&t).unwrap_or_else(|_| panic!("not json: {t}"));
        assert!(!err, "tool error: {t}");
        v
    }
}

pub fn path_of(root: &Path) -> String {
    root.display().to_string()
}
