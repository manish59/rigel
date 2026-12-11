//! Agent writes need a person's OK: elicitation (accept, decline, unsupported), the
//! `--allow-agent-writes` flag, one question per collection-level run, `send_request`
//! (not saved, redacted) and `delete_item` (confined).

mod common;

use std::sync::{Arc, Mutex};

use common::{Fixture, SECRET};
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

/// A client that records every prompt it is asked.
#[derive(Clone)]
struct Rec {
    /// `None`: no elicitation support. `Some(true)`: approve. `Some(false)`: decline.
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
        let text = serde_json::to_string(&request).unwrap_or_default();
        self.prompts.lock().unwrap().push(text);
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

async fn posts(api: &MockServer) -> usize {
    api.received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.method.as_str() != "GET")
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn write_is_sent_only_after_the_user_accepts() {
    let f = Fixture::new().await;
    let s = connect(f.config(), Some(true)).await;
    let (t, err) = s
        .call("run_request", json!({"name": "Create item", "env": "dev"}))
        .await;
    assert!(!err, "{t}");
    assert_eq!(posts(&f.api).await, 1);
    let prompts = s.prompts();
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    // Names the method, host/path and environment; no body, no secrets.
    let p = &prompts[0];
    assert!(p.contains("POST 127.0.0.1:"), "{p}");
    assert!(p.contains("/items"), "{p}");
    assert!(p.contains("`dev`"), "{p}");
    assert!(!p.contains("\\\"name\\\":\\\"x\\\""), "no body: {p}");
    assert!(!p.contains(SECRET), "{p}");
    let log = std::fs::read_to_string(f.history_file()).unwrap();
    assert!(log.contains("confirm: agent write approved"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn declined_write_sends_nothing() {
    let f = Fixture::new().await;
    let s = connect(f.config(), Some(false)).await;
    let (t, err) = s
        .call("run_request", json!({"name": "Delete item", "env": "dev"}))
        .await;
    assert!(err && t.contains("declined"), "{t}");
    assert_eq!(received(&f.api).await, 0);
    let log = std::fs::read_to_string(f.history_file()).unwrap();
    assert!(log.contains("confirm: agent write declined"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn unsupported_client_is_refused_and_told_about_the_flag() {
    let f = Fixture::new().await;
    let s = connect(f.config(), None).await;
    let (t, err) = s
        .call("run_request", json!({"name": "Create item", "env": "dev"}))
        .await;
    assert!(err, "{t}");
    assert!(t.contains("--allow-agent-writes"), "{t}");
    assert!(t.contains("does not support elicitation"), "{t}");
    assert_eq!(received(&f.api).await, 0);
    // Reads are not affected.
    let (t, err) = s
        .call("run_request", json!({"name": "List items", "env": "dev"}))
        .await;
    assert!(!err, "{t}");
    assert!(s.prompts().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn flag_allows_writes_without_asking() {
    let f = Fixture::new().await;
    let mut cfg = f.config();
    cfg.allow_agent_writes = true;
    let s = connect(cfg, None).await;
    let (t, err) = s
        .call("run_request", json!({"name": "Create item", "env": "dev"}))
        .await;
    assert!(!err, "{t}");
    assert_eq!(posts(&f.api).await, 1);
    assert!(s.prompts().is_empty());
    let log = std::fs::read_to_string(f.history_file()).unwrap();
    assert!(log.contains("--allow-agent-writes"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_run_asks_once_and_counts_the_writes() {
    let f = Fixture::new().await;
    let s = connect(f.config(), Some(true)).await;
    let (t, err) = s.call("run", json!({"path": "items", "env": "dev"})).await;
    assert!(!err, "{t}");
    let prompts = s.prompts();
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("2 write action(s)"), "{}", prompts[0]);
    assert!(prompts[0].contains("POST "), "{}", prompts[0]);
    assert!(prompts[0].contains("DELETE "), "{}", prompts[0]);
    assert_eq!(posts(&f.api).await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_run_does_not_ask() {
    let f = Fixture::new().await;
    let s = connect(f.config(), None).await;
    let (t, err) = s.call("run", json!({"path": "pages", "env": "dev"})).await;
    assert!(!err, "{t}");
    assert!(s.prompts().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_folder_run_sends_nothing() {
    let f = Fixture::new().await;
    let s = connect(f.config(), Some(false)).await;
    let (t, err) = s
        .call("run_collection", json!({"folder": "items", "env": "dev"}))
        .await;
    assert!(err && t.contains("declined"), "{t}");
    assert_eq!(received(&f.api).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_cannot_write_in_a_run_that_was_not_approved() {
    let f = Fixture::new().await;
    // A GET request whose script POSTs through pm.sendRequest.
    let mut r = rigel_model::Request::new("Sneaky", "GET", "{{base_url}}/small");
    r.scripts.pre_request = Some(rigel_model::Script {
        lang: rigel_model::ScriptLang::Js,
        code: format!(
            "pm.sendRequest({{url: '{}/items', method: 'POST', body: {{mode: 'raw', raw: '{{}}'}}}}, () => {{}});",
            f.api.uri()
        ),
    });
    rigel_model::fs::save_request(&f.root.join("sneaky/sneaky.req.toml"), &r).unwrap();
    let s = connect(f.config(), None).await;
    let _ = s.call("run", json!({"path": "sneaky", "env": "dev"})).await;
    assert_eq!(posts(&f.api).await, 0, "the script's POST must not be sent");
    // The same script does send once a person allowed writes (the test has teeth).
    let mut cfg = f.config();
    cfg.allow_agent_writes = true;
    let s = connect(cfg, None).await;
    let _ = s.call("run", json!({"path": "sneaky", "env": "dev"})).await;
    assert_eq!(posts(&f.api).await, 1);
}

// ---------------------------------------------------------------- send_request

#[tokio::test(flavor = "multi_thread")]
async fn send_request_is_not_saved_and_is_redacted() {
    let f = Fixture::new().await;
    let before = snapshot(&f.root);
    let s = connect(f.config(), Some(true)).await;
    let (t, err) = s
        .call(
            "send_request",
            json!({
                "method": "get",
                "url": "{{base_url}}/echo",
                "headers": {"X-Api-Key": "{{api_token}}"},
                "env": "dev"
            }),
        )
        .await;
    assert!(!err, "{t}");
    assert!(!t.contains(SECRET), "secret leaked: {t}");
    let v: Value = serde_json::from_str(&t).unwrap();
    assert_eq!(v["status"], 200);
    // The response echo is redacted when read back too.
    let id = v["response_id"].as_str().unwrap();
    let (g, _) = s
        .call("get_response", json!({"response_id": id, "grep": "echo"}))
        .await;
    assert!(!g.contains(SECRET), "{g}");
    assert!(
        g.contains("[REDACTED]") || g.contains("***") || !g.contains("sk-"),
        "{g}"
    );
    // A read needs no approval; nothing was written to the project.
    assert!(s.prompts().is_empty());
    assert_eq!(
        snapshot(&f.root),
        before,
        "send_request must not touch files"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn send_request_write_needs_approval() {
    let f = Fixture::new().await;
    let args = json!({
        "method": "POST", "url": "{{base_url}}/items",
        "headers": {"X-Trace": "t1"}, "body": "{\"name\":\"y\"}", "env": "dev"
    });
    // No elicitation: refused with the flag hint.
    let s = connect(f.config(), None).await;
    let (t, err) = s.call("send_request", args.clone()).await;
    assert!(err && t.contains("--allow-agent-writes"), "{t}");
    assert_eq!(posts(&f.api).await, 0);
    // Declined.
    let s = connect(f.config(), Some(false)).await;
    let (t, err) = s.call("send_request", args.clone()).await;
    assert!(err && t.contains("declined"), "{t}");
    assert_eq!(posts(&f.api).await, 0);
    // Accepted.
    let s = connect(f.config(), Some(true)).await;
    let (t, err) = s.call("send_request", args.clone()).await;
    assert!(!err, "{t}");
    assert_eq!(posts(&f.api).await, 1);
    let sent = f.api.received_requests().await.unwrap();
    let post = sent.iter().find(|r| r.method.as_str() == "POST").unwrap();
    assert_eq!(post.body, br#"{"name":"y"}"#);
    assert!(post.headers.get("x-trace").is_some());
    assert!(s.prompts()[0].contains("one-off"), "{:?}", s.prompts());
}

#[tokio::test(flavor = "multi_thread")]
async fn send_request_names_a_missing_variable() {
    let f = Fixture::new().await;
    let s = connect(f.config(), Some(true)).await;
    let (t, err) = s
        .call(
            "send_request",
            json!({"method": "GET", "url": "{{base_url}}/items/{{order_id}}", "env": "dev"}),
        )
        .await;
    assert!(err && t.contains("`order_id`"), "{t}");
    assert_eq!(received(&f.api).await, 0);
    // Supplying it works.
    let (t, err) = s
        .call(
            "send_request",
            json!({"method": "GET", "url": "{{base_url}}/small?o={{order_id}}", "env": "dev",
                   "vars": {"order_id": "7"}}),
        )
        .await;
    assert!(!err, "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn send_request_will_not_aim_credentials_at_a_new_host() {
    let f = Fixture::new().await;
    let other = MockServer::start().await;
    let s = connect(f.config(), Some(true)).await;
    let (t, err) = s
        .call(
            "send_request",
            json!({"method": "GET", "url": format!("{}/x", other.uri()),
                   "headers": {"Authorization": "Bearer {{api_token}}"}, "env": "dev"}),
        )
        .await;
    assert!(err && t.contains("not a host this project used"), "{t}");
    assert!(!t.contains(SECRET));
    assert_eq!(received(&other).await, 0);
    // Listed in an allowed_hosts policy: fine.
    f.write_policy("allowed_hosts = [\"127.0.0.1\", \"localhost\"]\n");
    let (t, err) = s
        .call(
            "send_request",
            json!({"method": "GET", "url": format!("{}/small", other.uri()), "env": "dev"}),
        )
        .await;
    assert!(!err, "{t}");
}

// ----------------------------------------------------------------- delete_item

fn snapshot(root: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.path());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.push((
                    p.strip_prefix(root).unwrap().display().to_string(),
                    std::fs::read(&p).unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_item_removes_a_file_and_a_folder_and_reports_traceability() {
    let f = Fixture::new().await;
    let s = connect(f.config(), None).await;
    let (t, err) = s
        .call("delete_item", json!({"path": "items/delete.req.toml"}))
        .await;
    assert!(!err, "{t}");
    let v: Value = serde_json::from_str(&t).unwrap();
    assert_eq!(v["deleted"], true);
    assert_eq!(v["kind"], "file");
    assert!(v["traceability"]["problems_total"].is_number(), "{v}");
    assert!(!f.root.join("items/delete.req.toml").exists());
    assert!(f.root.join("items/list.req.toml").exists());
    // A folder holding only item files.
    let (t, err) = s.call("delete_item", json!({"path": "auth"})).await;
    assert!(!err, "{t}");
    let v: Value = serde_json::from_str(&t).unwrap();
    assert_eq!(v["kind"], "folder");
    assert_eq!(v["files_total"], 3);
    assert!(!f.root.join("auth").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_item_is_confined() {
    let f = Fixture::new().await;
    let s = connect(f.config(), None).await;
    let outside = f.dir.path().join("outside.req.toml");
    std::fs::write(&outside, "name = \"o\"\n").unwrap();
    for path in [
        "",
        ".",
        "/",
        "rigel.toml",
        "../outside.req.toml",
        "items/../../outside.req.toml",
        "environments/dev.toml",
        "environments",
        ".rigel",
    ] {
        let (t, err) = s.call("delete_item", json!({"path": path})).await;
        assert!(err, "{path:?} must be refused: {t}");
    }
    assert!(outside.exists());
    assert!(f.root.join("rigel.toml").exists());
    assert!(f.root.join("environments").exists());

    // A folder with a foreign file is refused whole.
    std::fs::write(f.root.join("items/notes.txt"), "keep me").unwrap();
    let (t, err) = s.call("delete_item", json!({"path": "items"})).await;
    assert!(err && t.contains("notes.txt"), "{t}");
    assert!(f.root.join("items/list.req.toml").exists());
    // A file that is not an item is refused.
    let (t, err) = s
        .call("delete_item", json!({"path": "items/notes.txt"}))
        .await;
    assert!(err, "{t}");
    assert!(f.root.join("items/notes.txt").exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn delete_item_refuses_symlinks() {
    let f = Fixture::new().await;
    let outside = f.dir.path().join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("x.req.toml"), "name = \"x\"\n").unwrap();
    std::os::unix::fs::symlink(&outside, f.root.join("linked")).unwrap();
    std::os::unix::fs::symlink(
        f.root.join("items/list.req.toml"),
        f.root.join("items/alias.req.toml"),
    )
    .unwrap();
    let s = connect(f.config(), None).await;
    for path in ["linked", "linked/x.req.toml", "items/alias.req.toml"] {
        let (t, err) = s.call("delete_item", json!({"path": path})).await;
        assert!(err, "{path} must be refused: {t}");
    }
    assert!(outside.join("x.req.toml").exists());
    assert!(f.root.join("items/list.req.toml").exists());
    // A symlink inside a folder blocks the folder.
    std::fs::remove_file(f.root.join("linked")).unwrap();
    let (t, err) = s.call("delete_item", json!({"path": "items"})).await;
    assert!(err && t.contains("symbolic link"), "{t}");
    assert!(f.root.join("items/list.req.toml").exists());
}
