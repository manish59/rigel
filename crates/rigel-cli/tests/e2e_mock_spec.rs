//! `rigel mock --spec [--validate]` and `rigel mock record` through the real binary.
//! Local servers only (wiremock for the "real" API).

mod common;

use common::Coll;

const SPEC: &str = r##"openapi: 3.0.3
info: {title: Orders, version: "1"}
paths:
  /orders:
    get:
      parameters:
        - {name: page, in: query, required: true, schema: {type: integer}}
      responses:
        "200":
          description: ok
          content:
            application/json:
              example: [{id: 1}]
        "503":
          description: down
          content:
            application/json:
              example: {error: down}
"##;

/// A running `rigel mock ...` process; killed on drop.
struct Served {
    child: std::process::Child,
    addr: String,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start `rigel mock <args> --port 0` and wait for the "mocking ... on http://" line.
fn serve(args: &[&str]) -> Served {
    use std::io::{BufRead, BufReader};
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_rigel"))
        .arg("mock")
        .args(args)
        .args(["--port", "0"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let addr = loop {
        let line = lines.next().expect("mock exited early").unwrap();
        if line.starts_with("mocking ")
            && let Some(rest) = line.split("http://").nth(1)
        {
            break rest.trim().to_owned();
        }
    };
    Served { child, addr }
}

/// A raw HTTP/1.1 request; returns (status, body).
fn http(addr: &str, req: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = out.split_once("\r\n\r\n").map_or("", |x| x.1).to_owned();
    (status, body)
}

fn get(addr: &str, path: &str, extra: &str) -> (u16, String) {
    http(
        addr,
        &format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{extra}\r\n"),
    )
}

#[test]
fn mock_spec_serves_examples_and_validates() {
    let c = Coll::new();
    let spec = c.file("api.yaml", SPEC);
    let m = serve(&["--spec", spec.to_str().unwrap(), "--validate"]);
    let (status, body) = get(&m.addr, "/orders?page=2", "");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"id\": 1"), "{body}");
    let (status, body) = get(&m.addr, "/orders?page=2", "Prefer: code=503\r\n");
    assert_eq!(status, 503, "{body}");
    // Missing required query parameter: 400 problem details.
    let (status, body) = get(&m.addr, "/orders", "");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("\"page\""), "{body}");
    assert!(
        body.contains("Request does not match the API spec"),
        "{body}"
    );
}

#[test]
fn mock_spec_without_validate_accepts_anything() {
    let c = Coll::new();
    let spec = c.file("api.yaml", SPEC);
    let m = serve(&["--spec", spec.to_str().unwrap()]);
    assert_eq!(get(&m.addr, "/orders", "").0, 200);
}

fn mock_fixture(name: &str) -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rigel-mock/tests/fixtures")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

#[test]
fn mock_from_postman_collection() {
    let m = serve(&["--from", &mock_fixture("pets.postman.json")]);
    let (status, body) = get(&m.addr, "/pets", "");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("{\"id\":2}"), "{body}");
    let (status, _) = get(&m.addr, "/pets", "x-rigel-example: none found\r\n");
    assert_eq!(status, 404);
    assert_eq!(get(&m.addr, "/pets/7", "").0, 200);
}

#[test]
fn mock_from_har_capture() {
    let m = serve(&["--from", &mock_fixture("shop.har")]);
    let (status, body) = get(&m.addr, "/orders?page=1", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, "{\"orders\":[1,2]}");
}

#[test]
fn mock_from_prints_the_route_table() {
    use std::io::{BufRead, BufReader};
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args([
            "mock",
            "--from",
            &mock_fixture("pets.postman.json"),
            "--port",
            "0",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let lines: Vec<String> = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .take(5)
        .map(Result::unwrap)
        .collect();
    let _ = child.kill();
    let _ = child.wait();
    assert!(lines[0].starts_with("METHOD"), "{lines:?}");
    let all = lines.join("\n");
    assert!(all.contains("/pets/:id"), "{all}");
    assert!(all.contains("Generated 200"), "{all}");
}

#[test]
fn mock_from_validate_needs_openapi() {
    let out = common::rigel(&[
        "mock",
        "--from",
        &mock_fixture("shop.har"),
        "--validate",
        "--port",
        "0",
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs an OpenAPI spec"));
}

#[test]
fn mock_from_unknown_file_fails_correctly() {
    let c = Coll::new();
    let f = c.file("notes.txt", "hello");
    let out = common::rigel(&["mock", "--from", f.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not an OpenAPI spec"));
}

#[test]
fn mock_validate_without_spec_is_rejected() {
    let c = Coll::new();
    let out = common::rigel(&["mock", c.path().to_str().unwrap(), "--validate"]);
    assert!(!out.status.success());
}

#[tokio::test(flavor = "multi_thread")]
async fn mock_record_saves_redacted_examples_then_serves_them() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    // Split so the literal never looks like a committed key.
    let live_key = format!("{}{}", "sk_live_", "4eC39HqLyjWDarjtT1zdp7dc");
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/orders"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .insert_header("set-cookie", "sid=s3ss10n-c00kie-value")
                .set_body_string(format!("{{\"orders\":[7],\"key\":\"{live_key}\"}}")),
        )
        .mount(&api)
        .await;
    let c = Coll::new();
    c.req(
        "List",
        "method = \"GET\"\nurl = \"{{base}}/orders\"\n[auth]\ntype = \"bearer\"\ntoken = \"{{token}}\"\n",
    );
    c.file(
        "environments/dev.toml",
        format!(
            "name = \"dev\"\n[[variables]]\nkey = \"base\"\nvalue = \"{}\"\n[[variables]]\nkey = \"token\"\nvalue = \"\"\nsecret = true\n",
            api.uri()
        ),
    );
    let dir = c.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_rigel"))
            .args(["mock", "record", dir.to_str().unwrap(), "-e", "dev"])
            .env("RIGEL_SECRET_TOKEN", "tok-very-secret-123")
            .env("RIGEL_TRUST_FILE", dir.join(".trusted-store.toml"))
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("saved 1 example(s)"), "{text}");
    // The token went out on the wire...
    let sent = &api.received_requests().await.unwrap()[0];
    assert_eq!(
        sent.headers.get("authorization").unwrap(),
        "Bearer tok-very-secret-123"
    );
    // ...but no secret reached the request file.
    let file = std::fs::read_dir(c.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".req.toml"))
        .unwrap();
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("Recorded 200"), "{saved}");
    assert!(!saved.contains("tok-very-secret-123"), "{saved}");
    assert!(!saved.contains("s3ss10n-c00kie-value"), "{saved}");
    assert!(!saved.contains(&live_key), "{saved}");
    // Offline: the mock serves the recording.
    drop(api);
    let dir = c.path().to_str().unwrap().to_owned();
    let (status, body) = tokio::task::spawn_blocking(move || {
        let m = serve(&[&dir]);
        get(&m.addr, "/orders", "")
    })
    .await
    .unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("\"orders\":[7]"), "{body}");
}
