//! `create_connection` and `test_connection` over MCP, the way an assistant uses them: write
//! a connection, check it, write an item that uses it, run it. Secrets never appear in a
//! result; credentials and `allow_writes` are refused; untrusted projects cannot reach out.

mod common;

use common::{Fixture, SECRET, TestClient};
use rigel_model::{Environment, Variable};
use serde_json::{Value, json};

fn no() -> TestClient {
    TestClient { elicit: None }
}

fn dev(f: &Fixture, vars: &[(&str, &str, bool)]) {
    f.add_env(Environment {
        name: "dev".into(),
        color: None,
        variables: vars
            .iter()
            .map(|(k, v, secret)| Variable {
                key: (*k).into(),
                value: (*v).into(),
                secret: *secret,
                enabled: true,
                description: Default::default(),
            })
            .collect(),
        hosts: Default::default(),
    });
}

/// An (empty) SQLite file: read-only connections open an existing database, never create one.
fn sqlite_path(f: &Fixture) -> String {
    let p = f.dir.path().join("conn-test.db");
    std::fs::write(&p, b"").unwrap();
    p.display().to_string().replace('\\', "/")
}

#[tokio::test(flavor = "multi_thread")]
async fn create_test_use_and_run_a_database_connection() {
    let f = Fixture::new().await;
    dev(&f, &[("orders_db_file", &sqlite_path(&f), false)]);
    let mut s = f.connect(no()).await;

    let v = s
        .call_json(
            "create_connection",
            json!({"name": "orders-db", "kind": "sqlite",
                   "settings": {"database": "{{orders_db_file}}"}}),
        )
        .await;
    assert_eq!(v["written"], true, "{v}");
    assert_eq!(v["path"], "connections/databases/orders-db.toml");
    assert_eq!(v["read_only"], true);
    assert!(
        f.root
            .join("connections/databases/orders-db.toml")
            .is_file()
    );

    let v = s
        .call_json(
            "test_connection",
            json!({"name": "orders-db", "env": "dev"}),
        )
        .await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["family"], "databases");
    assert!(v["checked"].as_str().unwrap().contains("logged in"), "{v}");

    // The connection is usable by name in an item, and the item runs.
    let item = "name = \"Database answers\"\nkind = \"db\"\n\n[db]\nconnection = \"orders-db\"\nsql = \"SELECT 1 AS one\"\n";
    let v = s
        .call_json("create_item", json!({"folder": "checks", "toml": item}))
        .await;
    assert_eq!(v["written"], true, "{v}");
    assert!(
        !v["problems"].to_string().contains("missing-connection"),
        "{v}"
    );
    let v = s
        .call_json(
            "run",
            json!({"path": "checks/database-answers.req.toml", "env": "dev"}),
        )
        .await;
    assert_eq!(v["ok"], true, "{v:#}");

    // Read-only: a write through it is refused even though the agent wrote the connection.
    let w = "name = \"Write\"\nkind = \"db\"\n\n[db]\nconnection = \"orders-db\"\nsql = \"CREATE TABLE t (x int)\"\n";
    s.call_json("create_item", json!({"folder": "checks", "toml": w}))
        .await;
    let (t, _) = s
        .call(
            "run",
            json!({"path": "checks/write.req.toml", "env": "dev"}),
        )
        .await;
    let v: Value = serde_json::from_str(&t).unwrap_or(json!({"text": t}));
    assert_ne!(
        v["ok"], true,
        "a write through an agent-made connection ran: {t}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn credentials_and_writable_connections_are_refused() {
    let f = Fixture::new().await;
    let mut s = f.connect(no()).await;

    for (settings, why) in [
        (
            json!({"host": "db", "database": "orders", "password": SECRET}),
            "password_var",
        ),
        (
            json!({"host": "db", "database": "orders", "url": format!("postgres://app:{SECRET}@db/orders")}),
            "password in the URL",
        ),
        (
            json!({"database": "a.db", "allow_writes": true}),
            "writable",
        ),
    ] {
        let kind = if why == "writable" {
            "sqlite"
        } else {
            "postgres"
        };
        let (t, err) = s
            .call(
                "create_connection",
                json!({"name": "db", "kind": kind, "settings": settings}),
            )
            .await;
        assert!(err, "{t}");
        assert!(t.contains(why), "{t}");
    }
    assert!(!f.root.join("connections/databases/db.toml").exists());

    // Names cannot leave the connections folder; unknown kinds are named.
    let (t, err) = s
        .call(
            "create_connection",
            json!({"name": "../../evil", "kind": "sqlite", "settings": {"database": "a.db"}}),
        )
        .await;
    assert!(err && t.contains("invalid connection name"), "{t}");
    let (t, err) = s
        .call("create_connection", json!({"name": "x", "kind": "oracle"}))
        .await;
    assert!(err && t.contains("known kinds"), "{t}");
    for o in &s.outputs {
        assert!(!o.contains(SECRET), "secret in output: {o}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn brokers_get_a_reachability_check() {
    let f = Fixture::new().await;
    let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let open_port = open.local_addr().unwrap().port();
    let closed_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    dev(&f, &[("mail_port", &open_port.to_string(), false)]);
    let mut s = f.connect(no()).await;

    s.call_json(
        "create_connection",
        json!({"name": "mail", "kind": "smtp",
               "settings": {"host": "127.0.0.1", "port": "{{mail_port}}"}}),
    )
    .await;
    let v = s
        .call_json("test_connection", json!({"name": "mail", "env": "dev"}))
        .await;
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["checked"].as_str().unwrap().contains("no login"), "{v}");
    assert_eq!(v["addresses"][0]["port"], open_port);

    s.call_json(
        "create_connection",
        json!({"name": "events", "kind": "kafka",
               "settings": {"brokers": format!("127.0.0.1:{closed_port}")}}),
    )
    .await;
    let v = s
        .call_json("test_connection", json!({"name": "events", "env": "dev"}))
        .await;
    assert_eq!(v["ok"], false, "{v}");

    // redis is both: the agent must say which.
    let (t, err) = s
        .call(
            "create_connection",
            json!({"name": "cache", "kind": "redis", "settings": {"host": "127.0.0.1"}}),
        )
        .await;
    assert!(err && t.contains("family"), "{t}");
    drop(open);
}

#[tokio::test(flavor = "multi_thread")]
async fn untrusted_projects_cannot_test_connections() {
    let f = Fixture::new().await;
    dev(&f, &[("orders_db_file", &sqlite_path(&f), false)]);
    let mut s = f.connect_untrusted(no()).await;
    // Writing the file is authoring, like create_item: allowed.
    s.call_json(
        "create_connection",
        json!({"name": "orders-db", "kind": "sqlite",
               "settings": {"database": "{{orders_db_file}}"}}),
    )
    .await;
    let (t, err) = s
        .call(
            "test_connection",
            json!({"name": "orders-db", "env": "dev"}),
        )
        .await;
    assert!(err && t.contains("trusted"), "{t}");
    let (t, err) = s
        .call("test_connection", json!({"name": "nope", "env": "dev"}))
        .await;
    assert!(err, "{t}");
}

/// A database connection saved before the session (`{{orders_db_host}}`, the stored password
/// `secret` supplied as `RIGEL_SECRET_<secret>`), and a listener standing in for a host the
/// agent controls.
fn saved_postgres(f: &Fixture, secret: &str) -> std::net::TcpListener {
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    dev(
        f,
        &[
            ("orders_db_host", "db.example.invalid", false),
            ("orders_db_port", "5432", false),
        ],
    );
    common::expect_env(&format!("RIGEL_SECRET_{secret}"), SECRET);
    let dir = f.root.join("connections/databases");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("orders-db.toml"),
        format!("kind = \"postgres\"\nhost = \"{{{{orders_db_host}}}}\"\nport = \"{{{{orders_db_port}}}}\"\n\
         database = \"orders\"\nuser = \"app\"\npassword_var = \"{secret}\"\n",
    ))
    .unwrap();
    trap
}

fn nothing_reached(trap: &std::net::TcpListener) {
    match trap.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("the agent's host was contacted: {other:?}"),
    }
}

/// RIGEL-AUDIT-072/018: an agent that points a saved database connection at its own host
/// (`set_env_var`) cannot make test_connection log in there with the stored password.
#[tokio::test(flavor = "multi_thread")]
async fn redirected_database_connection_cannot_log_in_elsewhere() {
    let f = Fixture::new().await;
    let trap = saved_postgres(&f, "ORDERS_DB_PASSWORD_072A");
    let port = trap.local_addr().unwrap().port().to_string();
    let mut s = f.connect_writes(no()).await;
    for (k, v) in [
        ("orders_db_host", "127.0.0.1"),
        ("orders_db_port", port.as_str()),
    ] {
        let (t, err) = s
            .call("set_env_var", json!({"env": "dev", "key": k, "value": v}))
            .await;
        assert!(!err, "{t}");
    }
    let (t, err) = s
        .call(
            "test_connection",
            json!({"name": "orders-db", "env": "dev"}),
        )
        .await;
    assert!(
        t.contains("not a host this project used"),
        "error={err}: {t}"
    );
    assert!(!t.contains(SECRET), "{t}");
    nothing_reached(&trap);
}

/// RIGEL-AUDIT-077: a PostgreSQL URL whose authority is a connection endpoint the project used
/// (a saved environment value) but whose query string (`?host=&port=`) sends the driver elsewhere
/// cannot carry the saved password there. The agent supplies the URL by creating a plain
/// variable named like the connection's `url_var` secret.
#[tokio::test(flavor = "multi_thread")]
async fn query_string_host_cannot_redirect_a_database_login() {
    let f = Fixture::new().await;
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let trap_port = trap.local_addr().unwrap().port();
    let api_port = url::Url::parse(&f.api.uri()).unwrap().port().unwrap();
    // The authority is a known connection endpoint (an HTTP origin alone would not count,
    // RIGEL-AUDIT-082), so only the query string's host is new.
    let known_db = format!("postgres://127.0.0.1:{api_port}/orders");
    dev(&f, &[("legacy_db_url", known_db.as_str(), false)]);
    common::expect_env("RIGEL_SECRET_ORDERS_DB_PASSWORD_077", SECRET);
    common::expect_env(
        "RIGEL_SECRET_ORDERS_DB_URL_077",
        "postgres://app@db.example.invalid:5432/orders",
    );
    let dir = f.root.join("connections/databases");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("orders-db.toml"),
        "kind = \"postgres\"\nurl_var = \"ORDERS_DB_URL_077\"\nuser = \"app\"\n\
         password_var = \"ORDERS_DB_PASSWORD_077\"\n",
    )
    .unwrap();
    let mut s = f.connect_writes(no()).await;
    let evil =
        format!("postgres://app@127.0.0.1:{api_port}/orders?host=127.0.0.1&port={trap_port}");
    let (t, err) = s
        .call(
            "set_env_var",
            json!({"env": "dev", "key": "ORDERS_DB_URL_077", "value": evil}),
        )
        .await;
    assert!(!err, "{t}");
    let (t, _) = s
        .call(
            "test_connection",
            json!({"name": "orders-db", "env": "dev"}),
        )
        .await;
    assert!(t.contains(&format!("127.0.0.1:{trap_port}")), "{t}");
    assert!(t.contains("refused") || t.contains("not a host"), "{t}");
    assert!(!t.contains(SECRET), "{t}");
    nothing_reached(&trap);
}

/// RIGEL-AUDIT-072: the same for a run of a db item, and for a connection file the agent
/// replaced (`create_connection` with `replace`).
#[tokio::test(flavor = "multi_thread")]
async fn replaced_database_connection_cannot_be_used_by_a_run() {
    let f = Fixture::new().await;
    let trap = saved_postgres(&f, "ORDERS_DB_PASSWORD_072B");
    let port = trap.local_addr().unwrap().port();
    let mut s = f.connect_writes(no()).await;
    let v = s
        .call_json(
            "create_connection",
            json!({"name": "orders-db", "kind": "postgres", "replace": true,
                   "settings": {"host": "127.0.0.1", "port": port, "database": "orders",
                                "user": "app", "password_var": "ORDERS_DB_PASSWORD_072B"}}),
        )
        .await;
    assert_eq!(v["written"], true, "{v}");
    let item = "name = \"Orders\"\nkind = \"db\"\n\n[db]\nconnection = \"orders-db\"\nsql = \"SELECT 1\"\n";
    s.call_json("create_item", json!({"folder": "checks", "toml": item}))
        .await;
    let (t, _) = s
        .call(
            "run",
            json!({"path": "checks/orders.req.toml", "env": "dev"}),
        )
        .await;
    assert!(t.contains("not a host this project used"), "{t}");
    assert!(!t.contains(SECRET), "{t}");
    nothing_reached(&trap);
}

/// The saved host itself is still usable: the check only refuses hosts that are new.
#[tokio::test(flavor = "multi_thread")]
async fn saved_database_host_passes_the_session_host_check() {
    let f = Fixture::new().await;
    let _trap = saved_postgres(&f, "ORDERS_DB_PASSWORD_072C");
    let mut s = f.connect(no()).await;
    let (t, _) = s
        .call(
            "test_connection",
            json!({"name": "orders-db", "env": "dev"}),
        )
        .await;
    assert!(!t.contains("not a host this project used"), "{t}");
}

/// RIGEL-AUDIT-018: `allowed_hosts` applies to database connections, as the test_connection
/// description says: a saved connection to a host the list leaves out is not opened.
#[tokio::test(flavor = "multi_thread")]
async fn allowed_hosts_applies_to_database_connections() {
    let f = Fixture::new().await;
    let trap = saved_postgres(&f, "ORDERS_DB_PASSWORD_018");
    let port = trap.local_addr().unwrap().port().to_string();
    // The saved environment itself points at the listener; only the policy stands in the way.
    dev(
        &f,
        &[
            ("orders_db_host", "127.0.0.1", false),
            ("orders_db_port", port.as_str(), false),
        ],
    );
    f.write_policy("allowed_hosts = [\"api.example.com\"]\n");
    let mut s = f.connect(no()).await;
    let (t, _) = s
        .call(
            "test_connection",
            json!({"name": "orders-db", "env": "dev"}),
        )
        .await;
    assert!(t.contains("refused by policy"), "{t}");
    nothing_reached(&trap);
}

/// A saved message item that names its own broker (`[message] address`) is a host the
/// project used: a run of it is not refused by the session host check.
#[tokio::test(flavor = "multi_thread")]
async fn saved_inline_broker_passes_the_session_host_check() {
    let f = Fixture::new().await;
    // The broker: accepts and hangs up, so the run fails fast after the check.
    let broker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = broker.local_addr().unwrap().port();
    let reached = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = reached.clone();
    std::thread::spawn(move || {
        for c in broker.incoming().flatten() {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            drop(c);
        }
    });
    let dir = f.root.join("checks");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("inline.req.toml"),
        format!(
            "name = \"Inline broker\"\nkind = \"message\"\n\n[message]\nsource = \"redis:orders\"\n\
             address = \"redis://127.0.0.1:{port}\"\n\n[message.publish]\nvalue = \"x\"\n"
        ),
    )
    .unwrap();
    let mut s = f.connect_writes(no()).await;
    let (t, _) = s
        .call("run", json!({"path": "checks/inline.req.toml"}))
        .await;
    assert!(!t.contains("not a host this project used"), "{t}");
    assert!(
        reached.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "the saved broker was not contacted: {t}"
    );
}

/// RIGEL-AUDIT-082: HTTP origins and connection endpoints are separate session-start sets.
/// An agent that points a saved database connection at the project's own API host:port
/// (known only as an HTTP origin) is refused like any other new host: the API's address does
/// not make a database login there a known endpoint.
#[tokio::test(flavor = "multi_thread")]
async fn database_connection_cannot_borrow_the_api_host_port() {
    let f = Fixture::new().await;
    let _trap = saved_postgres(&f, "ORDERS_DB_PASSWORD_082");
    let api_port = url::Url::parse(&f.api.uri())
        .unwrap()
        .port()
        .unwrap()
        .to_string();
    let mut s = f.connect_writes(no()).await;
    for (k, v) in [
        ("orders_db_host", "127.0.0.1"),
        ("orders_db_port", api_port.as_str()),
    ] {
        let (t, err) = s
            .call("set_env_var", json!({"env": "dev", "key": k, "value": v}))
            .await;
        assert!(!err, "{t}");
    }
    let (t, err) = s
        .call(
            "test_connection",
            json!({"name": "orders-db", "env": "dev"}),
        )
        .await;
    assert!(
        t.contains("not a host this project used"),
        "a database connection to the API's host:port must not count as known (error={err}): {t}"
    );
    assert!(!t.contains(SECRET), "{t}");
}

/// RIGEL-AUDIT-082, the other way: a one-off HTTP request to a host:port the project knew
/// only as a non-HTTP endpoint (a saved SSE item's server) is not a known HTTP origin.
#[tokio::test(flavor = "multi_thread")]
async fn http_request_cannot_borrow_a_connection_endpoint() {
    let f = Fixture::new().await;
    let stream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&stream)
        .await;
    let dir = f.root.join("checks");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("events.req.toml"),
        format!(
            "name = \"Events\"\nkind = \"sse\"\nurl = \"{}/events\"\n",
            stream.uri()
        ),
    )
    .unwrap();
    let mut s = f.connect(no()).await;
    let (t, err) = s
        .call(
            "send_request",
            json!({"method": "GET", "url": format!("{}/admin", stream.uri())}),
        )
        .await;
    assert!(
        err && t.contains("not a host this project used"),
        "an HTTP request to a host:port known only as a stream endpoint must not count as \
         known: {t}"
    );
    assert_eq!(stream.received_requests().await.unwrap().len(), 0);
}
