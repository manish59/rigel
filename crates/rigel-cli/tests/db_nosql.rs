//! `rigel db query` against Redis (a fake RESP server) and DynamoDB (wiremock).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};

fn rigel(args: &[&str]) -> Output {
    rigel_isolated()
        .args(args)
        .env("RIGEL_TRUST", "1")
        .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
        .env("AWS_SECRET_ACCESS_KEY", "secret")
        .env("AWS_REGION", "us-east-1")
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn collection(dir: &Path, name: &str, conn: &str) -> String {
    std::fs::write(dir.join("rigel.toml"), "name = \"t\"\n").unwrap();
    std::fs::write(dir.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    std::fs::create_dir_all(dir.join("connections/databases")).unwrap();
    std::fs::write(dir.join(format!("connections/databases/{name}.toml")), conn).unwrap();
    dir.to_string_lossy().into_owned()
}

/// A tiny RESP server: GET k -> "v1", SET -> OK, everything else -> PONG.
fn fake_redis() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for sock in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut w = sock.try_clone().unwrap();
                let mut r = BufReader::new(sock);
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let Ok(n) = line.trim()[1..].parse::<usize>() else {
                        break;
                    };
                    let mut cmd = Vec::new();
                    for _ in 0..n {
                        line.clear();
                        r.read_line(&mut line).unwrap();
                        let len: usize = line.trim()[1..].parse().unwrap();
                        let mut b = vec![0u8; len + 2];
                        r.read_exact(&mut b).unwrap();
                        b.truncate(len);
                        cmd.push(String::from_utf8_lossy(&b).into_owned());
                    }
                    let reply = match cmd[0].to_ascii_uppercase().as_str() {
                        "GET" => "$2\r\nv1\r\n",
                        "SET" => "+OK\r\n",
                        _ => "+PONG\r\n",
                    };
                    w.write_all(reply.as_bytes()).unwrap();
                }
            });
        }
    });
    port
}

#[test]
fn redis_op_flags_and_statement_format() {
    let port = fake_redis();
    let dir = tempfile::tempdir().unwrap();
    let c = collection(
        dir.path(),
        "cache",
        &format!("kind = \"redis\"\nhost = \"127.0.0.1\"\nport = {port}\n"),
    );

    let o = rigel(&[
        "--json", "db", "query", &c, "cache", "--op", "get", "--target", "k",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("v1"), "{}", out(&o));

    // The raw statement format is the same thing.
    let o = rigel(&[
        "db",
        "query",
        &c,
        "cache",
        "--sql",
        r#"SELECT {"op":"get","target":"k"}"#,
    ]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("v1"), "{}", out(&o));

    // Writes are refused on a read-only connection, allowed with --allow-writes.
    let o = rigel(&[
        "db", "query", &c, "cache", "--op", "set", "--target", "k", "--args", r#"["x"]"#,
    ]);
    assert!(!o.status.success());
    assert!(err(&o).contains("read-only"), "{}", err(&o));
    let o = rigel(&[
        "db",
        "query",
        &c,
        "cache",
        "--op",
        "set",
        "--target",
        "k",
        "--args",
        r#"["x"]"#,
        "--allow-writes",
    ]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
fn op_needs_a_nosql_connection_and_valid_json() {
    let dir = tempfile::tempdir().unwrap();
    let c = collection(dir.path(), "pg", "kind = \"postgres\"\n");
    let o = rigel(&["db", "query", &c, "pg", "--op", "get"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("mongodb, redis or dynamodb"),
        "{}",
        err(&o)
    );

    let dir2 = tempfile::tempdir().unwrap();
    let c = collection(dir2.path(), "r", "kind = \"redis\"\n");
    let o = rigel(&["db", "query", &c, "r", "--op", "get", "--args", "{nope"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("not valid JSON"), "{}", err(&o));
}

#[tokio::test(flavor = "multi_thread")]
async fn dynamodb_get_item() {
    use wiremock::matchers::{header, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("x-amz-target", "DynamoDB_20120810.GetItem"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"Item": {"id": {"S": "u1"}, "age": {"N": "30"}}}"#,
            "application/x-amz-json-1.0",
        ))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = collection(
        dir.path(),
        "users",
        &format!(
            "kind = \"dynamodb\"\n[options]\nregion = \"us-east-1\"\nendpoint = \"{}\"\n",
            server.uri()
        ),
    );
    let o = tokio::task::spawn_blocking(move || {
        rigel(&[
            "--json",
            "db",
            "query",
            &c,
            "users",
            "--op",
            "get_item",
            "--target",
            "Users",
            "--args",
            r#"{"key":{"id":"u1"}}"#,
        ])
    })
    .await
    .unwrap();
    assert!(o.status.success(), "{}", err(&o));
    let v: serde_json::Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(v["data"]["rows"][0]["id"], "u1", "{v}");
    assert_eq!(v["data"]["rows"][0]["age"], 30, "{v}");
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
