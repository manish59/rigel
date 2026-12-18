//! ADR 0048 (agent parity): create_project from the home folder after the user confirms,
//! paging cursors and reviewed not-secret overrides, cross-test `params` / `auth`, and folder
//! fixtures over MCP. Loopback only.

mod common;

use std::path::{Path, PathBuf};

use common::{Session, TestClient};
use rigel_mcp::{McpConfig, RigelMcp};
use rmcp::ServiceExt;
use serde_json::{Value, json};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn base_cfg(data: &Path) -> McpConfig {
    let mut cfg = McpConfig::with_defaults(vec![]);
    cfg.cache_dir = data.join("cache");
    cfg.data_dir = data.join("data");
    cfg.user_policy = None;
    cfg
}

async fn session(cfg: McpConfig, elicit: Option<bool>) -> Session {
    let (st, ct) = tokio::io::duplex(1 << 20);
    let server = RigelMcp::new(cfg);
    tokio::spawn(async move {
        if let Ok(s) = server.serve(st).await {
            let _ = s.waiting().await;
        }
    });
    Session {
        client: TestClient { elicit }.serve(ct).await.unwrap(),
        outputs: vec![],
    }
}

/// A server started "in the home folder" (`create_in_home`), creating below `home`.
async fn home_session(home: &Path, data: &Path, elicit: Option<bool>) -> Session {
    let mut cfg = base_cfg(data);
    cfg.create_root = Some(home.to_owned());
    cfg.create_in_home = true;
    session(cfg, elicit).await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_project_below_home_needs_a_dir_and_the_users_yes() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let aux = tempfile::tempdir().unwrap();

    // The user approves: only a relative folder below home, never home itself or hidden ones.
    let mut s = home_session(&home, aux.path(), Some(true)).await;
    for bad in [
        json!({}),
        json!({"dir": ""}),
        json!({"dir": "."}),
        json!({"dir": "../elsewhere"}),
        json!({"dir": "a/../../x"}),
        json!({"dir": "/tmp/rigel-nope"}),
        json!({"dir": ".ssh/keys"}),
        json!({"dir": "work/.hidden"}),
    ] {
        let (t, err) = s.call("create_project", bad.clone()).await;
        assert!(err && t.contains("home folder"), "{bad}: {t}");
    }
    assert!(!home.join("rigel-project.toml").exists());
    // A symlink below home that leads out of it is refused.
    #[cfg(unix)]
    {
        let outside = d.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("link")).unwrap();
        let (t, err) = s.call("create_project", json!({"dir": "link/p"})).await;
        assert!(err, "{t}");
        assert!(!outside.join("p/rigel-project.toml").exists());
    }
    let v = s
        .call_json("create_project", json!({"dir": "work/orders-validation"}))
        .await;
    assert!(
        home.join("work/orders-validation/rigel-project.toml")
            .is_file()
    );
    assert_eq!(v["switched"], true);

    // Declined, or a client that cannot ask: nothing is written.
    let home2 = d.path().join("home2");
    std::fs::create_dir_all(&home2).unwrap();
    let mut s = home_session(&home2, aux.path(), Some(false)).await;
    let (t, err) = s.call("create_project", json!({"dir": "p"})).await;
    assert!(err && t.contains("declined"), "{t}");
    let mut s = home_session(&home2, aux.path(), None).await;
    let (t, err) = s.call("create_project", json!({"dir": "p"})).await;
    assert!(err && t.contains("cannot ask"), "{t}");
    assert!(!home2.join("p").exists());
}

/// A trusted project at `root` with one collection `tests`; returns the collection path.
fn project(root: &Path, base_url: &str) -> PathBuf {
    write(
        root,
        "rigel-project.toml",
        "name = \"P\"\nenvironment = \"local\"\n",
    );
    write(
        root,
        "environments/local.toml",
        &format!(
            "name = \"local\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"{base_url}\"\n\n\
             [[variables]]\nkey = \"api_token\"\nvalue = \"\"\nsecret = true\n"
        ),
    );
    write(root, "collections/tests/rigel.toml", "name = \"tests\"\n");
    root.join("collections/tests")
}

async fn project_session(root: &Path, coll: &Path, data: &Path, trusted: bool) -> Session {
    let mut cfg = base_cfg(data);
    cfg.collections = vec![coll.to_owned()];
    if trusted {
        cfg.trusted_roots = vec![root.to_owned()];
    }
    session(cfg, None).await
}

#[tokio::test(flavor = "multi_thread")]
async fn paging_cursors_pass_overrides_are_a_persons_and_listed() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("p");
    let coll = project(&root, "http://127.0.0.1:9");
    let aux = tempfile::tempdir().unwrap();
    let mut s = project_session(&root, &coll, aux.path(), true).await;

    // The value that was refused in the field: a date and a counter under continuationToken.
    let item = |v: &str| {
        json!({"folder": "oq", "toml": format!(
            "name = \"Runs page 2\"\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/runs\"\n\n\
             [[params]]\nkey = \"continuationToken\"\nvalue = \"{v}\"\n")})
    };
    let w = s.call_json("create_item", item("2026-12-03%7C1")).await;
    assert_eq!(w["written"], true, "{w}");
    // A random-looking token under the same name is still refused.
    let mut bad = item("x9Qm2LpZ7vRt4KwB8nYc");
    bad["file"] = json!("other");
    let (t, err) = s.call("create_item", bad).await;
    assert!(err && t.contains("literal credential"), "{t}");
    // set_env_var weighs the value too.
    s.call_json(
        "set_env_var",
        json!({"env": "local", "key": "continuationToken", "value": "20"}),
    )
    .await;
    let (t, err) = s
        .call(
            "set_env_var",
            json!({"env": "local", "key": "continuationToken", "value": "x9Qm2LpZ7vRt4KwB8nYc"}),
        )
        .await;
    assert!(err, "{t}");

    // Agents cannot write the override file through any write tool.
    let (t, err) = s
        .call(
            "update_item",
            json!({"path": "not-secret.toml", "toml": "[[not_secret]]\n"}),
        )
        .await;
    assert!(err, "{t}");
    let (t, err) = s
        .call(
            "create_item",
            json!({"folder": "", "file": "not-secret.toml", "toml": "name = \"x\"\nmethod = \"GET\"\nurl = \"{{base_url}}\"\n"}),
        )
        .await;
    assert!(!root.join("not-secret.toml").exists(), "{t} {err}");
    assert!(!coll.join("not-secret.toml").exists());

    // A person's reviewed override shows in validate.
    write(
        &root,
        "not-secret.toml",
        "[[not_secret]]\npath = \"collections/tests/oq/runs-page-2.req.toml\"\nkey = \"continuationToken\"\nreason = \"paging cursor (reviewed)\"\n",
    );
    let v = s.call_json("validate", json!({})).await;
    let o = &v["overrides"][0];
    assert_eq!(o["key"], "continuationToken", "{v}");
    assert_eq!(o["reason"], "paging cursor (reviewed)");
}

#[tokio::test(flavor = "multi_thread")]
async fn cross_test_http_steps_take_params_and_auth() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("p");
    let coll = project(&root, "http://127.0.0.1:9");
    let aux = tempfile::tempdir().unwrap();
    let mut s = project_session(&root, &coll, aux.path(), true).await;
    let step = |params: Value, auth: Value| {
        json!({"folder": "runs", "steps": [{
            "type": "http", "name": "List runs", "url": "{{base_url}}/runs",
            "params": params, "auth": auth, "expect_status": 200}]})
    };
    let w = s
        .call_json(
            "create_cross_test",
            step(
                json!([{"key": "page", "value": "2"}, {"key": "continuationToken", "value": "2026-12-03%7C1"}]),
                json!({"type": "bearer", "token": "{{api_token}}"}),
            ),
        )
        .await;
    assert_eq!(w["written"], true, "{w}");
    let file = std::fs::read_dir(coll.join("runs"))
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(".req.toml"))
        .unwrap()
        .path();
    let r: rigel_model::Request = toml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(r.params.len(), 2);
    assert_eq!(r.params[0].key, "page");
    assert_eq!(
        r.auth,
        rigel_model::Auth::Bearer {
            token: "{{api_token}}".into()
        }
    );

    // Validated like items: literal secrets in auth or params are refused, nothing written.
    for (params, auth) in [
        (
            json!([]),
            json!({"type": "bearer", "token": "sk-live-abcdefghijklmnop1234"}),
        ),
        (
            json!([{"key": "api_key", "value": "x9Qm2LpZ7vRt4KwB8nYc"}]),
            json!({"type": "none"}),
        ),
    ] {
        let mut a = step(params, auth);
        a["folder"] = json!("bad");
        let (t, err) = s.call("create_cross_test", a).await;
        assert!(err && t.contains("literal credential"), "{t}");
        assert!(!coll.join("bad").exists());
    }
    // Wrong shapes say what to write.
    let mut a = step(json!(["{{order_id}}"]), json!(null));
    a["folder"] = json!("bad2");
    let (t, err) = s.call("create_cross_test", a).await;
    assert!(err && t.contains("query parameters"), "{t}");
    let mut a = step(json!([]), json!({"type": "nope"}));
    a["folder"] = json!("bad3");
    let (t, err) = s.call("create_cross_test", a).await;
    assert!(err && t.contains("not a valid auth"), "{t}");
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A project whose `flow` folder starts a throttling mock and checks it answers 429 first.
fn fixture_project(root: &Path, port: u16) -> PathBuf {
    let coll = project(root, &format!("http://127.0.0.1:{port}"));
    write(root, "mocks/api/rigel.toml", "name = \"Mock\"\n");
    write(
        root,
        "mocks/api/items.req.toml",
        "name = \"Items\"\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n\n[[examples]]\nname = \"ok\"\nstatus = 200\nbody = '{\"items\": []}'\n",
    );
    write(
        &coll,
        "flow/folder.toml",
        &format!(
            "name = \"Flow\"\n\n[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/api\"\nport = {port}\nfaults = [\"GET /items=status:429@1\"]\n"
        ),
    );
    write(
        &coll,
        "flow/01-throttled.req.toml",
        "name = \"Throttled\"\nseq = 1\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n\n\
         [scripts.tests]\ncode = \"pm.test('429 first', () => pm.response.to.have.status(429));\"\n",
    );
    write(
        &coll,
        "flow/02-then-ok.req.toml",
        "name = \"Then ok\"\nseq = 2\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n\n\
         [scripts.tests]\ncode = \"pm.test('200 after', () => pm.response.to.have.status(200));\"\n",
    );
    coll
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_start_fixtures_fresh_and_the_tools_manage_them() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("p");
    let port = free_port();
    let coll = fixture_project(&root, port);
    let aux = tempfile::tempdir().unwrap();
    let mut s = project_session(&root, &coll, aux.path(), true).await;

    // Every run starts the throttle fresh: the stateful scenario passes each time.
    for _ in 0..2 {
        let v = s
            .call_json("run_collection", json!({"folder": "flow", "env": "local"}))
            .await;
        assert_eq!(v["ok"], true, "{v}");
        assert!(
            v["fixtures"][0]
                .as_str()
                .unwrap()
                .contains("fixture mock mocks/api"),
            "{v}"
        );
    }
    // Stopped after each run.
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();

    // Session fixtures: started once, runs reset them; reset and stop work.
    let v = s
        .call_json("start_fixtures", json!({"folder": "flow"}))
        .await;
    assert_eq!(
        v["run_values"]["rigel_mock_base"],
        format!("http://127.0.0.1:{port}")
    );
    let (t, err) = s.call("start_fixtures", json!({"folder": "flow"})).await;
    assert!(err && t.contains("already running"), "{t}");
    let v = s
        .call_json("run", json!({"path": "flow", "env": "local"}))
        .await;
    assert_eq!(v["ok"], true, "{v}");
    s.call_json("reset_fixtures", json!({})).await;
    let v = s.call_json("stop_fixtures", json!({})).await;
    assert_eq!(v["stopped"][0]["kind"], "mock");
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    let (t, err) = s.call("reset_fixtures", json!({})).await;
    assert!(err && t.contains("no fixtures"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fixtures_need_a_trusted_project() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("p");
    let port = free_port();
    let coll = fixture_project(&root, port);
    let aux = tempfile::tempdir().unwrap();
    let mut s = project_session(&root, &coll, aux.path(), false).await;
    let (t, err) = s.call("start_fixtures", json!({"folder": "flow"})).await;
    assert!(err && t.contains("trusted"), "{t}");
    let (t, _) = s
        .call("run_collection", json!({"folder": "flow", "env": "local"}))
        .await;
    assert!(t.contains("not started"), "{t}");
    // Nothing listens.
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
}
