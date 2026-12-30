//! Execution tests: run generated snippets against a local echo server and
//! check that the server receives exactly the request that was described.
//! Tests skip (with a note) when the needed toolchain is missing.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_codegen::{CodegenOptions, Target, generate};
use rigel_engine::http::PreparedPart;
use rigel_engine::{PreparedBody, PreparedRequest};
use rigel_script::Header;

#[derive(Debug, Clone)]
struct Received {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn read_request(mut s: TcpStream) -> Option<Received> {
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        if let Some(p) = find(&buf, b"\r\n\r\n") {
            break p;
        }
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let mut body = buf[head_end + 4..].to_vec();
    let get = |n: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.clone())
    };
    if let Some(len) = get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        while body.len() < len {
            let n = s.read(&mut tmp).ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(len);
    } else if get("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
        // Decode chunked: read until the terminating 0 chunk.
        let mut raw = body;
        while find(&raw, b"0\r\n\r\n").is_none() {
            let n = s.read(&mut tmp).ok()?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&tmp[..n]);
        }
        let mut out = Vec::new();
        let mut rest = &raw[..];
        while let Some(p) = find(rest, b"\r\n") {
            let size =
                usize::from_str_radix(std::str::from_utf8(&rest[..p]).ok()?.trim(), 16).ok()?;
            if size == 0 {
                break;
            }
            out.extend_from_slice(&rest[p + 2..p + 2 + size]);
            rest = &rest[p + 2 + size + 2..];
        }
        body = out;
    }
    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
    let _ = s.flush();
    Some(Received {
        method,
        target,
        headers,
        body,
    })
}

struct Echo {
    port: u16,
    log: Arc<Mutex<Vec<Received>>>,
}

fn echo_server() -> Echo {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let l2 = log.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            if let Some(r) = read_request(conn) {
                l2.lock().unwrap().push(r);
            }
        }
    });
    Echo { port, log }
}

fn h(k: &str, v: &str) -> Header {
    Header {
        key: k.into(),
        value: v.into(),
    }
}

const HOSTILE: &str = "{\"a\":\"q\\\" ' $HOME `id` %s %d \\\\ \\n done\",\"u\":\"\u{e9}\u{4e16}\u{1F600}\"}\nline2 $(whoami) \"end\"";

fn cases(port: u16) -> Vec<(&'static str, PreparedRequest)> {
    let base = format!("http://127.0.0.1:{port}");
    vec![
        (
            "json-post",
            PreparedRequest {
                method: "POST".into(),
                url: format!("{base}/v1/items?limit=10&q=a%20b"),
                headers: vec![
                    h("Content-Type", "application/json"),
                    h("X-Test", "it's a \"test\" $x `y` %z"),
                    h("Authorization", "Bearer abc.def"),
                ],
                body: PreparedBody::Bytes(HOSTILE.as_bytes().to_vec().into()),
            },
        ),
        (
            "urlencoded-put",
            PreparedRequest {
                method: "PUT".into(),
                url: format!("{base}/form"),
                headers: vec![h("Content-Type", "application/x-www-form-urlencoded")],
                body: PreparedBody::Bytes(b"a=1&b=%24x&c=%60y%60".to_vec().into()),
            },
        ),
        (
            "get-plain",
            PreparedRequest {
                method: "GET".into(),
                url: format!("{base}/plain?x=1&y=%20z"),
                headers: vec![h("Accept", "application/json"), h("X-Empty-Ish", "1")],
                body: PreparedBody::None,
            },
        ),
        (
            "delete-with-body",
            PreparedRequest {
                method: "DELETE".into(),
                url: format!("{base}/d"),
                headers: vec![h("Content-Type", "text/plain")],
                body: PreparedBody::Bytes("bye \u{e9}\n".as_bytes().to_vec().into()),
            },
        ),
        (
            "multipart",
            PreparedRequest {
                method: "POST".into(),
                url: format!("{base}/upload"),
                headers: vec![h("X-Id", "7")],
                body: PreparedBody::Multipart(vec![
                    PreparedPart {
                        key: "title".into(),
                        value: "hello \"world\" $x `y` \u{e9}".as_bytes().to_vec().into(),
                        file_name: None,
                        ..PreparedPart::default()
                    },
                    PreparedPart {
                        key: "other".into(),
                        value: "second".as_bytes().to_vec().into(),
                        file_name: None,
                        ..PreparedPart::default()
                    },
                ]),
            },
        ),
    ]
}

fn have(cmd: &str, arg: &str) -> bool {
    Command::new(cmd)
        .arg(arg)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Whether `tool` can run (`found`). A missing tool fails the test when `RIGEL_REQUIRE_TOOLS`
/// names it (CI lists the tools its runners have); otherwise it prints a skip note that
/// `cargo test` shows, so a missing tool is never a silent pass (RIGEL-AUDIT-056).
fn tool_present(found: bool, tool: &str) -> bool {
    if found {
        return true;
    }
    let required = std::env::var("RIGEL_REQUIRE_TOOLS").unwrap_or_default();
    assert!(
        !required.split([' ', ',']).any(|t| t == tool),
        "{tool} is not installed, but RIGEL_REQUIRE_TOOLS lists it"
    );
    // Straight to the stderr handle: libtest hides `eprintln!` output of passing tests.
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stderr(),
        "SKIPPED, not run: {tool} is not installed"
    );
    false
}

fn have_python_module(module: &str) -> bool {
    Command::new("python3")
        .args(["-c", &format!("import {module}")])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Run `snippet` with `how`, then verify the echo server saw `req`.
fn run_case(target: Target, how: &dyn Fn(&std::path::Path, &str) -> Command) {
    let echo = echo_server();
    let dir = tempfile::tempdir().unwrap();
    for (name, req) in cases(echo.port) {
        let before = echo.log.lock().unwrap().len();
        let snippet = generate(&req, target, &CodegenOptions::default());
        let mut cmd = how(dir.path(), &snippet);
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{target:?}/{name} failed: {}\n--- snippet ---\n{snippet}",
            String::from_utf8_lossy(&out.stderr)
        );
        let log = echo.log.lock().unwrap();
        assert_eq!(log.len(), before + 1, "{target:?}/{name}: no request seen");
        let got = &log[before];
        let want_target = req
            .url
            .split_once(&format!("127.0.0.1:{}", echo.port))
            .unwrap()
            .1;
        assert_eq!(got.method, req.method, "{target:?}/{name} method");
        assert_eq!(got.target, want_target, "{target:?}/{name} path");
        for hd in &req.headers {
            let seen = got
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&hd.key))
                .unwrap_or_else(|| panic!("{target:?}/{name}: header {} missing", hd.key));
            assert_eq!(seen.1, hd.value, "{target:?}/{name} header {}", hd.key);
        }
        match &req.body {
            PreparedBody::Bytes(b) => {
                assert_eq!(got.body, b.to_vec(), "{target:?}/{name} body");
            }
            PreparedBody::None => assert!(got.body.is_empty(), "{target:?}/{name} body"),
            PreparedBody::File { .. } => {}
            PreparedBody::Multipart(parts) => {
                let ct = got
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                assert!(ct.starts_with("multipart/form-data"), "{ct}");
                let body = String::from_utf8_lossy(&got.body);
                for p in parts {
                    assert!(
                        body.contains(&format!("name=\"{}\"", p.key)),
                        "{target:?}/{name}: part {} name missing",
                        p.key
                    );
                    assert!(
                        body.contains(&String::from_utf8_lossy(&p.value).into_owned()),
                        "{target:?}/{name}: part {} value missing",
                        p.key
                    );
                }
            }
        }
    }
}

// Windows: Git Bash hands curl.exe its arguments through the ANSI code page, so
// non-ASCII bodies arrive as `?` whatever the snippet says. The PowerShell and cmd
// targets cover Windows.
#[test]
#[cfg_attr(
    windows,
    ignore = "bash snippets are not run on Windows (Git Bash mangles non-ASCII arguments)"
)]
fn curl_bash_executes_identically() {
    if !tool_present(have("curl", "--version"), "curl") {
        return;
    }
    // From a file, not `sh -c <snippet>`: Windows re-encodes command-line arguments
    // (non-ASCII becomes `?`, backslashes are rewritten), which no pasted snippet suffers.
    run_case(Target::CurlBash, &script_runner("sh", "snippet.sh", &[]));
}

fn script_runner(
    exe: &'static str,
    file: &'static str,
    pre: &'static [&'static str],
) -> impl Fn(&std::path::Path, &str) -> Command {
    move |dir, snippet| {
        let path = dir.join(file);
        std::fs::write(&path, snippet).unwrap();
        let mut c = Command::new(exe);
        c.args(pre).arg(&path);
        c
    }
}

#[test]
fn python_http_client_executes_identically() {
    if !tool_present(have("python3", "--version"), "python3") {
        return;
    }
    run_case(
        Target::PythonHttpClient,
        &script_runner("python3", "snippet.py", &["-I"]),
    );
}

#[test]
fn python_requests_executes_identically() {
    if !tool_present(have_python_module("requests"), "python3-requests") {
        return;
    }
    run_case(
        Target::PythonRequests,
        &script_runner("python3", "snippet.py", &["-I"]),
    );
}

#[test]
fn python_httpx_executes_identically() {
    if !tool_present(have_python_module("httpx"), "python3-httpx") {
        return;
    }
    run_case(
        Target::PythonHttpx,
        &script_runner("python3", "snippet.py", &["-I"]),
    );
}

#[test]
fn elixir_req_executes_identically() {
    if !tool_present(have("elixir", "--version"), "elixir") {
        return;
    }
    run_case(
        Target::ElixirReq,
        &script_runner("elixir", "snippet.exs", &[]),
    );
}

#[test]
fn node_https_executes_identically() {
    if !tool_present(have("node", "--version"), "node") {
        return;
    }
    run_case(Target::NodeHttps, &script_runner("node", "snippet.js", &[]));
}

#[test]
fn node_fetch_executes_identically() {
    if !tool_present(have("node", "--version"), "node") {
        return;
    }
    run_case(
        Target::JavascriptFetch,
        &script_runner("node", "snippet.js", &[]),
    );
}

#[test]
fn ruby_net_http_executes_identically() {
    if !tool_present(have("ruby", "--version"), "ruby") {
        return;
    }
    run_case(
        Target::RubyNetHttp,
        &script_runner("ruby", "snippet.rb", &[]),
    );
}

#[test]
fn java_http_executes_identically() {
    // `java Main.java` runs a single source file (JDK 11+), no build step.
    // `java --version` (two dashes) exists from JDK 9; the Windows runner's default is JDK 8,
    // which treats `Main.java` as a class name.
    if !tool_present(
        have("javac", "-version") && have("java", "--version"),
        "java",
    ) {
        return;
    }
    run_case(Target::JavaHttp, &script_runner("java", "Main.java", &[]));
}

#[test]
fn swift_urlsession_executes_identically() {
    if !tool_present(have("swift", "--version"), "swift") {
        return;
    }
    run_case(
        Target::SwiftUrlsession,
        &script_runner("swift", "snippet.swift", &[]),
    );
}
