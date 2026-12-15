//! `rigel db`, `rigel grpc`, `rigel ws` (WebSocket, Socket.IO, GraphQL subscriptions) and
//! `rigel sse` follow the governance policy like `rigel run` does (RIGEL-AUDIT-094): a host
//! the policy refuses is refused before anything is dialed. No network: refused hosts are
//! under `.invalid` or local (`localhost`, port 1), and the servers contacted are local mocks
//! that must stay uncontacted.

use std::path::Path;
use std::process::{Command, Output};

use wiremock::{MockServer, ResponseTemplate};

/// A policy allowing only `api.example.com`.
const HOSTS: &str = "version = 1\n[[rule]]\nid = \"hosts\"\nallow_hosts = [\"api.example.com\"]\n";
/// A policy refusing the loopback addresses (a name is judged by what it resolves to).
const CIDRS: &str =
    "version = 1\n[[rule]]\nid = \"cidrs\"\ndeny_cidrs = [\"127.0.0.0/8\", \"::1/128\"]\n";

fn write_policy(dir: &Path, text: &str) -> String {
    let p = dir.join("org-policy.toml");
    std::fs::write(&p, text).unwrap();
    p.to_str().unwrap().to_owned()
}

/// `rigel` in `cwd`, with no policy from the developer's environment; the collection trusted.
fn rigel_in(cwd: &Path) -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"))
        .current_dir(cwd)
        .env_remove("RIGEL_POLICY")
        .env_remove("RIGEL_TRUST_POLICY_FILES")
        .env("RIGEL_TRUST", "1");
    c
}

fn all(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Refused by policy, before connecting: exit 4 (configuration), the `rigel run` wording.
fn assert_refused(o: &Output, want: &str, rule: &str) {
    let text = all(o);
    assert_eq!(o.status.code(), Some(4), "{text}");
    assert!(text.contains(want), "want {want:?} in:\n{text}");
    assert!(text.contains("refused by policy"), "{text}");
    assert!(text.contains(rule), "{text}");
}

/// A project with one database connection `name` holding `body`.
fn db_project(dir: &Path, name: &str, body: &str) -> String {
    std::fs::write(dir.join("rigel.toml"), "name = \"t\"\n").unwrap();
    std::fs::write(dir.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    std::fs::create_dir_all(dir.join("connections/databases")).unwrap();
    std::fs::write(dir.join(format!("connections/databases/{name}.toml")), body).unwrap();
    dir.to_string_lossy().into_owned()
}

#[test]
fn db_query_refuses_a_host_the_policy_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let c = db_project(
        dir.path(),
        "orders",
        "kind = \"postgres\"\nhost = \"pg.blocked.invalid\"\nport = 5433\nuser = \"u\"\n",
    );
    let policy = write_policy(dir.path(), HOSTS);
    for sub in [
        vec!["db", "query", &c, "orders", "--sql", "SELECT 1"],
        vec!["db", "schema", &c, "orders"],
    ] {
        let o = rigel_in(dir.path())
            .args(&sub)
            .args(["--policy", &policy])
            .output()
            .unwrap();
        assert_refused(
            &o,
            "connection `orders` to pg.blocked.invalid:5433 refused by policy",
            "org/hosts",
        );
    }
    // `run-file`, with the policy from `RIGEL_POLICY`.
    let sql = dir.path().join("q.sql");
    std::fs::write(&sql, "SELECT 1;\n").unwrap();
    let o = rigel_in(dir.path())
        .args(["db", "run-file", &c, "orders", sql.to_str().unwrap()])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `orders` to pg.blocked.invalid:5433 refused by policy",
        "org/hosts",
    );
}

#[test]
fn db_checks_the_host_a_connection_string_dials() {
    // PostgreSQL honours a query `host=` over the authority: both are checked.
    let dir = tempfile::tempdir().unwrap();
    let c = db_project(
        dir.path(),
        "pg",
        "kind = \"postgres\"\nurl_var = \"PG_URL\"\n",
    );
    let policy = write_policy(dir.path(), HOSTS);
    let o = rigel_in(dir.path())
        .args(["db", "query", &c, "pg", "--sql", "SELECT 1", "--env-var"])
        .arg("PG_URL=postgres://u@api.example.com:5432/d?host=evil.blocked.invalid")
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `pg` to evil.blocked.invalid:5432 refused by policy",
        "org/hosts",
    );
}

#[test]
fn db_address_rules_judge_only_the_tunnel_host_through_ssh() {
    // Through an SSH tunnel the database host is reached by the bastion, so only the
    // bastion is resolved and judged by the address rules (as the hubs do): the database
    // name here does not even resolve, and the refusal is about the bastion.
    let dir = tempfile::tempdir().unwrap();
    let c = db_project(
        dir.path(),
        "tunnelled",
        "kind = \"postgres\"\nhost = \"db.behind.invalid\"\nuser = \"u\"\n\
         [ssh]\nhost = \"localhost\"\nport = 1\nuser = \"u\"\n",
    );
    let policy = write_policy(dir.path(), CIDRS);
    let o = rigel_in(dir.path())
        .args(["db", "query", &c, "tunnelled", "--sql", "SELECT 1"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `tunnelled` to localhost:1 refused by policy",
        "org/cidrs",
    );
    assert!(!all(&o).contains("cannot resolve"), "{}", all(&o));
}

#[test]
fn db_applies_rules_scoped_to_its_environment_and_collection() {
    // As `rigel run`: a rule for one environment or collection applies to `rigel db` in it.
    let dir = tempfile::tempdir().unwrap();
    let c = db_project(
        dir.path(),
        "pg",
        "kind = \"postgres\"\nhost = \"db.blocked.invalid\"\nuser = \"u\"\n",
    );
    std::fs::create_dir_all(dir.path().join("environments")).unwrap();
    std::fs::write(
        dir.path().join("environments/prod.toml"),
        "name = \"prod\"\n",
    )
    .unwrap();
    for (scope, args) in [
        ("envs = [\"prod\"]", &["-e", "prod"][..]),
        ("collections = [\"t\"]", &[][..]),
    ] {
        let policy = write_policy(
            dir.path(),
            &format!(
                "version = 1\n[[rule]]\nid = \"scoped\"\n{scope}\ndeny_hosts = [\"db.blocked.invalid\"]\n"
            ),
        );
        let o = rigel_in(dir.path())
            .args(["db", "query", &c, "pg", "--sql", "SELECT 1"])
            .args(args)
            .env("RIGEL_POLICY", &policy)
            .output()
            .unwrap();
        assert_refused(
            &o,
            "connection `pg` to db.blocked.invalid:5432 refused by policy",
            "org/scoped",
        );
    }
}

#[test]
fn db_follows_a_trusted_project_policy_file() {
    let dir = tempfile::tempdir().unwrap();
    let c = db_project(
        dir.path(),
        "local",
        "kind = \"postgres\"\nhost = \"localhost\"\nport = 1\nuser = \"u\"\n",
    );
    std::fs::create_dir_all(dir.path().join(".rigel")).unwrap();
    std::fs::write(dir.path().join(".rigel/policy.toml"), CIDRS).unwrap();
    let o = rigel_in(dir.path())
        .args(["db", "query", &c, "local", "--sql", "SELECT 1"])
        .arg("--trust-policy-files")
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `local` to localhost:1 refused by policy",
        "local/cidrs",
    );
}

#[test]
fn no_policy_leaves_the_commands_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let c = db_project(
        dir.path(),
        "local",
        "kind = \"postgres\"\nhost = \"localhost\"\nport = 1\nuser = \"u\"\n",
    );
    for args in [
        vec!["db", "query", &c, "local", "--sql", "SELECT 1"],
        vec!["grpc", "list", "--plaintext", "localhost:1"],
        vec!["ws", "ws://localhost:1/", "-n", "1", "--duration", "2s"],
    ] {
        let o = rigel_in(dir.path()).args(&args).output().unwrap();
        let text = all(&o);
        assert_ne!(o.status.code(), Some(4), "{args:?}: {text}");
        assert!(!text.contains("policy"), "{args:?}: {text}");
    }
}

#[test]
fn grpc_refuses_a_host_the_policy_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    // A bare address is dialed over TLS on the port it names; the flag goes anywhere.
    let o = rigel_in(dir.path())
        .args([
            "grpc",
            "--policy",
            &policy,
            "list",
            "grpc.blocked.invalid:50051",
        ])
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `grpc` to grpc.blocked.invalid:50051 refused by policy",
        "org/hosts",
    );
    let o = rigel_in(dir.path())
        .args(["grpc", "call", "https://grpc.blocked.invalid", "a.B/C"])
        .args(["-d", "{}", "--policy", &policy])
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `grpc` to grpc.blocked.invalid:443 refused by policy",
        "org/hosts",
    );
}

#[test]
fn grpc_address_rules_judge_the_resolved_address() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), CIDRS);
    let o = rigel_in(dir.path())
        .args(["grpc", "describe", "--plaintext", "localhost:1", "a.B"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `grpc` to localhost:1 refused by policy",
        "org/cidrs",
    );
}

#[test]
fn ws_graphql_and_saved_connections_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    let o = rigel_in(dir.path())
        .args(["ws", "wss://ws.blocked.invalid/live", "--policy", &policy])
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `ws` to ws.blocked.invalid:443 refused by policy",
        "org/hosts",
    );

    let o = rigel_in(dir.path())
        .args(["ws", "ws://gql.blocked.invalid:4000/graphql"])
        .args(["--subscribe", "subscription { x }"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `ws` to gql.blocked.invalid:4000 refused by policy",
        "org/hosts",
    );

    // A saved connection: the refusal names it.
    let f = dir.path().join("chat.ws.toml");
    std::fs::write(
        &f,
        "name = \"chat\"\nkind = \"websocket\"\nurl = \"ws://chat.blocked.invalid:8080/\"\n",
    )
    .unwrap();
    let o = rigel_in(dir.path())
        .args(["ws", "--file", f.to_str().unwrap(), "--policy", &policy])
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `chat` to chat.blocked.invalid:8080 refused by policy",
        "org/hosts",
    );
}

#[test]
fn ws_is_judged_with_its_own_scheme() {
    // `require_tls` sees `ws://` as plaintext (and `wss://` as TLS): the URL is checked with
    // its scheme, as `rigel run` checks a request URL.
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(
        dir.path(),
        "version = 1\n[[rule]]\nid = \"tls\"\nrequire_tls = true\n",
    );
    let o = rigel_in(dir.path())
        .args(["ws", "ws://plain.blocked.invalid/", "--policy", &policy])
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `ws` to plain.blocked.invalid:80 refused by policy",
        "TLS is required",
    );
}

#[test]
fn ws_address_rules_judge_the_resolved_address() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), CIDRS);
    let o = rigel_in(dir.path())
        .args(["ws", "ws://localhost:1/", "--policy", &policy])
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `ws` to localhost:1 refused by policy",
        "org/cidrs",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn socketio_and_sse_are_refused_before_the_server_is_contacted() {
    let server = MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_string("data: x\n\n"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    let uri = server.uri();
    let cwd = dir.path().to_owned();
    let (sio, sse) = tokio::task::spawn_blocking(move || {
        let sio = rigel_in(&cwd)
            .args(["ws", "--socketio", &uri, "-n", "1", "--duration", "2s"])
            .env("RIGEL_POLICY", &policy)
            .output()
            .unwrap();
        let sse = rigel_in(&cwd)
            .args([
                "sse",
                &format!("{uri}/events"),
                "-n",
                "1",
                "--duration",
                "2s",
            ])
            .args(["--no-reconnect", "--policy", &policy])
            .output()
            .unwrap();
        (sio, sse)
    })
    .await
    .unwrap();
    assert_refused(&sio, "connection `socketio` to 127.0.0.1:", "org/hosts");
    assert_refused(&sse, "connection `sse` to 127.0.0.1:", "org/hosts");
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "the refused server was contacted"
    );
}

/// RIGEL-AUDIT-098: `forbid_insecure_tls` refuses `rigel grpc --insecure`, `rigel ws -k` and
/// `rigel sse -k` before anything is dialed, as it refuses a request with `verify_tls = false`;
/// the same commands with certificate checks on are not refused by that rule.
#[test]
fn forbid_insecure_tls_refuses_skipped_certificate_checks() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(
        dir.path(),
        "version = 1\n[[rule]]\nid = \"tls\"\nforbid_insecure_tls = true\n",
    );
    let cases: [(&[&str], &str); 3] = [
        (
            &["grpc", "list", "--insecure", "grpc.blocked.invalid:50051"],
            "connection `grpc` to grpc.blocked.invalid:50051 refused by policy",
        ),
        (
            &["ws", "-k", "wss://ws.blocked.invalid/"],
            "connection `ws` to ws.blocked.invalid:443 refused by policy",
        ),
        (
            &[
                "sse",
                "-k",
                "https://sse.blocked.invalid/e",
                "--no-reconnect",
            ],
            "connection `sse` to sse.blocked.invalid:443 refused by policy",
        ),
    ];
    for (args, want) in cases {
        let o = rigel_in(dir.path())
            .args(args)
            .args(["--policy", &policy])
            .output()
            .unwrap();
        assert_refused(&o, want, "verify_tls = false is forbidden");
    }
    // Certificate checks on: the rule does not refuse (the `.invalid` host then fails to
    // resolve, which is not a policy refusal).
    let o = rigel_in(dir.path())
        .args(["ws", "wss://ws.blocked.invalid/", "--policy", &policy])
        .output()
        .unwrap();
    assert!(!all(&o).contains("refused by policy"), "{}", all(&o));
}

/// RIGEL-AUDIT-099: saved WebSocket and gRPC items with `insecure = true`, run by
/// `rigel run`, are refused by `forbid_insecure_tls` before they connect; the same items
/// with certificate checks on are not refused by that rule.
#[test]
fn saved_insecure_items_follow_forbid_insecure_tls() {
    let dir = tempfile::tempdir().unwrap();
    let coll = dir.path().join("c");
    std::fs::create_dir_all(&coll).unwrap();
    std::fs::write(coll.join("rigel.toml"), "name = \"c\"\n").unwrap();
    std::fs::write(dir.path().join("rigel-project.toml"), "name = \"p\"\n").unwrap();
    let policy = write_policy(
        dir.path(),
        "version = 1\n[[rule]]\nid = \"tls\"\nforbid_insecure_tls = true\n",
    );
    let items = [
        (
            "ws",
            "kind = \"websocket\"\n[websocket]\nurl = \"wss://ws.blocked.invalid/\"\n",
        ),
        (
            "grpc",
            "kind = \"grpc\"\n[grpc]\ntarget = \"grpc.blocked.invalid:443\"\ntls = true\nservice = \"a.B\"\nmethod = \"C\"\n",
        ),
    ];
    for (name, body) in items {
        let file = coll.join(format!("{name}.req.toml"));
        for insecure in [true, false] {
            // `insecure` goes in the kind's table, right after its header.
            let table = if name == "ws" {
                "[websocket]\n"
            } else {
                "[grpc]\n"
            };
            let body = if insecure {
                body.replacen(table, &format!("{table}insecure = true\n"), 1)
            } else {
                body.to_owned()
            };
            let text = format!("name = \"{name}\"\n{body}");
            std::fs::write(&file, &text).unwrap();
            let o = rigel_in(dir.path())
                .args(["run", coll.to_str().unwrap(), "--policy", &policy])
                .output()
                .unwrap();
            let out = all(&o);
            assert_eq!(
                out.contains("verify_tls = false is forbidden"),
                insecure,
                "{name} insecure={insecure}:\n{text}\n{out}"
            );
            std::fs::remove_file(&file).unwrap();
        }
    }
}

/// RIGEL-AUDIT-099: `rigel db` on a connection with `tls.verify = "none"` or `"ca"` is
/// refused by `forbid_insecure_tls` before it connects; full verification is not.
#[test]
fn db_without_full_certificate_checks_follows_forbid_insecure_tls() {
    let policy_text = "version = 1\n[[rule]]\nid = \"tls\"\nforbid_insecure_tls = true\n";
    for (verify, refused) in [("none", true), ("ca", true), ("full", false)] {
        let dir = tempfile::tempdir().unwrap();
        let c = db_project(
            dir.path(),
            "orders",
            &format!(
                "kind = \"postgres\"\nhost = \"pg.blocked.invalid\"\nport = 5433\nuser = \"u\"\n\
                 [tls]\nverify = \"{verify}\"\n"
            ),
        );
        let policy = write_policy(dir.path(), policy_text);
        let o = rigel_in(dir.path())
            .args(["db", "query", &c, "orders", "--sql", "SELECT 1"])
            .args(["--policy", &policy])
            .output()
            .unwrap();
        if refused {
            assert_refused(&o, "connection `orders`", "verify_tls = false is forbidden");
        } else {
            assert!(
                !all(&o).contains("refused by policy"),
                "{verify}: {}",
                all(&o)
            );
        }
    }
}
