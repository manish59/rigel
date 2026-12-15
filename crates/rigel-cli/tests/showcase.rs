//! Runs `examples/showcase` end to end, offline.
//!
//! A small fake app (below) plays the system under test: it implements the
//! endpoints the showcase collection calls, and for `/signup` it sends mail, a
//! webhook and an SMS to the capture servers that `rigel run --capture` starts.
//! A tiny DNS responder serves the `pm.dns.resolve` checks.
//!
//! Set `SHOWCASE_KEEP=<dir>` to keep the reports and command output (used to
//! produce the samples in `docs/testing-guide.md`).

#![allow(clippy::cmp_owned)]

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const MAIL_CODE: &str = "482913";
const SMS_CODE: &str = "731065";
const STATIC_TOKEN: &str = "showcase-static-token";

// ---------------------------------------------------------------------------
// Small encoders
// ---------------------------------------------------------------------------

fn b64(bytes: &[u8], url_safe: bool) -> String {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let table = if url_safe { URL } else { STD };
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(table[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else if !url_safe {
                out.push('=');
            }
        }
    }
    out
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn make_jwt() -> String {
    let header = b64(br#"{"alg":"HS256","typ":"JWT"}"#, true);
    let iat = now_secs();
    let payload =
        json!({"sub": "1", "role": "admin", "iss": "showcase-app", "iat": iat, "exp": iat + 3600});
    format!(
        "{header}.{}.{}",
        b64(payload.to_string().as_bytes(), true),
        b64(b"not-a-real-signature", true)
    )
}

// ---------------------------------------------------------------------------
// Talking to the capture servers (plain std sockets, like a real app would)
// ---------------------------------------------------------------------------

fn read_smtp_reply(r: &mut BufReader<TcpStream>) {
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 || line.as_bytes().get(3) != Some(&b'-') {
            return;
        }
    }
}

fn send_mail(host: &str, port: u16, from: &str, to: &str, subject: &str, body: &str) {
    let Ok(stream) = TcpStream::connect((host, port)) else {
        return;
    };
    let mut w = stream.try_clone().unwrap();
    let mut r = BufReader::new(stream);
    read_smtp_reply(&mut r); // 220 greeting
    let message = format!(
        "From: Showcase <{from}>\r\nTo: {to}\r\nSubject: {subject}\r\nContent-Type: text/plain\r\n\r\n{body}\r\n.\r\n"
    );
    for (cmd, expect_reply) in [
        ("EHLO app.showcase.test\r\n".to_owned(), true),
        (format!("MAIL FROM:<{from}>\r\n"), true),
        (format!("RCPT TO:<{to}>\r\n"), true),
        ("DATA\r\n".to_owned(), true),
        (message, true),
        ("QUIT\r\n".to_owned(), false),
    ] {
        let _ = w.write_all(cmd.as_bytes());
        if expect_reply {
            read_smtp_reply(&mut r);
        }
    }
}

fn http_post(base: &str, path: &str, content_type: &str, body: &str) {
    let hostport = base.trim_start_matches("http://");
    let Ok(mut s) = TcpStream::connect(hostport) else {
        return;
    };
    let _ = write!(
        s,
        "POST {path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut sink = Vec::new();
    let _ = s.read_to_end(&mut sink);
}

// ---------------------------------------------------------------------------
// The fake app
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Inner {
    events: Vec<String>,
    tenants: HashMap<String, String>,
    tenants_deleted: usize,
    echoes: Vec<Value>,
    polls: HashMap<String, u32>,
    seq: u32,
    flaky_calls: u32,
    tokens: HashSet<String>,
    orders: HashSet<String>,
}

#[derive(Default)]
struct App {
    inner: Mutex<Inner>,
}

fn users() -> Vec<Value> {
    vec![
        json!({"id": 1, "name": "Ada", "role": "admin", "email": "ada@example.test", "active": true, "tags": ["founder", "staff"], "manager": null}),
        json!({"id": 2, "name": "Grace", "role": "user", "email": "grace@example.test", "active": true, "tags": ["staff"], "manager": 1}),
        json!({"id": 3, "name": "Linus", "role": "user", "email": "linus@example.test", "active": false, "tags": [], "manager": 1}),
    ]
}

fn json_resp(status: u16, v: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(v.to_string(), "application/json")
}

fn unauthorized() -> ResponseTemplate {
    json_resp(401, &json!({"error": "unauthorized"}))
        .insert_header("WWW-Authenticate", "Bearer realm=\"showcase\"")
}

fn header(req: &Request, name: &str) -> Option<String> {
    req.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

impl App {
    fn bearer_ok(&self, req: &Request) -> bool {
        let Some(h) = header(req, "authorization") else {
            return false;
        };
        let Some(token) = h.strip_prefix("Bearer ") else {
            return false;
        };
        token == STATIC_TOKEN || self.inner.lock().unwrap().tokens.contains(token)
    }

    fn graphql(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let query = body["query"].as_str().unwrap_or("");
        if query.contains("user(") {
            let id = body["variables"]["id"].as_str().unwrap_or("0").to_owned();
            let user = users()
                .into_iter()
                .find(|u| u["id"].to_string() == id)
                .map(|u| json!({"id": id, "name": u["name"], "role": u["role"]}))
                .unwrap_or(Value::Null);
            return json_resp(200, &json!({"data": {"user": user}}));
        }
        json_resp(
            200,
            &json!({"errors": [{"message": "Cannot query field \"nonsense\" on type \"Query\"."}]}),
        )
    }

    fn signup(&self, req: &Request) -> ResponseTemplate {
        let b: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let text = |k: &str| b[k].as_str().unwrap_or("").to_owned();
        let (email, phone, run, base) = (
            text("email"),
            text("phone"),
            text("run_id"),
            text("http_base"),
        );
        let (smtp_host, smtp_port) = (text("smtp_host"), b["smtp_port"].as_u64().unwrap_or(0));
        // The app sends its mail, webhook and SMS in the background, like a real one.
        std::thread::spawn(move || {
            send_mail(
                &smtp_host,
                smtp_port as u16,
                "noreply@showcase.test",
                &email,
                "Welcome to Showcase",
                &format!(
                    "Hi! Your code is {MAIL_CODE}.\r\nOr confirm here: http://app.showcase.test/verify?token=abc123\r\n"
                ),
            );
            let hook = json!({"event": "user.signed_up", "email": email}).to_string();
            http_post(
                &base,
                &format!("/hooks/run-{run}/signup"),
                "application/json",
                &hook,
            );
            let form = format!(
                "To=%2B15550001111&From=%2B15559998888&Body=Your+verification+code+is+{SMS_CODE}"
            );
            let _ = &phone;
            http_post(
                &base,
                &format!("/2010-04-01/Accounts/run-{run}/Messages.json"),
                "application/x-www-form-urlencoded",
                &form,
            );
        });
        json_resp(202, &json!({"status": "pending"}))
    }
}

impl Respond for App {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let path = req.url.path().to_owned();
        let method = req.method.as_str().to_owned();
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
        match (method.as_str(), seg.as_slice()) {
            ("GET", ["health"]) => {
                let n = self.inner.lock().unwrap().seq;
                json_resp(
                    200,
                    &json!({"status": "ok", "version": "1.4.2", "checks": {"database": "up", "cache": "up"}}),
                )
                .insert_header("X-Request-Id", format!("req-{n:08x}").as_str())
            }
            ("GET", ["text"]) => {
                ResponseTemplate::new(200).set_body_raw("Hello, Rigel!", "text/plain")
            }
            ("GET", ["users"]) => json_resp(200, &json!({"users": users(), "total": 3})),
            ("GET", ["users", id]) => {
                match users().into_iter().find(|u| u["id"].to_string() == *id) {
                    Some(u) => json_resp(200, &u),
                    None => json_resp(404, &json!({"error": "user not found"})),
                }
            }
            ("POST", ["users"]) => {
                let mut u = body.clone();
                u["id"] = json!(4);
                json_resp(201, &u).insert_header("Location", "/users/4")
            }
            ("POST", ["login"]) => {
                if body["username"] == "ada" && body["password"] == "lovelace-pw" {
                    let token = make_jwt();
                    self.inner.lock().unwrap().tokens.insert(token.clone());
                    json_resp(
                        200,
                        &json!({"token": token, "user": {"id": 1, "name": "Ada"}}),
                    )
                } else {
                    json_resp(401, &json!({"error": "bad credentials"}))
                }
            }
            ("GET", ["me"]) => {
                if self.bearer_ok(req) {
                    json_resp(200, &json!({"id": 1, "name": "Ada", "role": "admin"}))
                } else {
                    unauthorized()
                }
            }
            ("POST", ["orders"]) => {
                if !self.bearer_ok(req) {
                    return unauthorized();
                }
                let mut g = self.inner.lock().unwrap();
                g.seq += 1;
                let id = format!("ord-{}", g.seq);
                g.orders.insert(id.clone());
                json_resp(
                    201,
                    &json!({"id": id, "status": "PENDING", "owner": 1, "item": body["item"], "quantity": body["quantity"]}),
                )
            }
            ("GET", ["orders", id]) | ("DELETE", ["orders", id]) => {
                if !self.bearer_ok(req) {
                    return unauthorized();
                }
                let mut g = self.inner.lock().unwrap();
                if !g.orders.contains(*id) {
                    return json_resp(404, &json!({"error": "order not found"}));
                }
                if method == "DELETE" {
                    g.orders.remove(*id);
                    ResponseTemplate::new(204)
                } else {
                    json_resp(200, &json!({"id": id, "status": "PENDING", "owner": 1}))
                }
            }
            ("POST", ["jobs"]) => {
                let mut g = self.inner.lock().unwrap();
                g.seq += 1;
                let id = format!("job-{}", g.seq);
                json_resp(202, &json!({"id": id, "status": "QUEUED"}))
            }
            ("GET", ["jobs", id]) => {
                let mut g = self.inner.lock().unwrap();
                let n = g.polls.entry((*id).to_owned()).or_insert(0);
                *n += 1;
                // Eventually consistent: DONE only from the third look on.
                let v = match *n {
                    1 => json!({"id": id, "status": "QUEUED"}),
                    2 => json!({"id": id, "status": "RUNNING"}),
                    _ => json!({"id": id, "status": "DONE", "result": "ok"}),
                };
                json_resp(200, &v)
            }
            ("GET", ["flaky"]) => {
                let mut g = self.inner.lock().unwrap();
                g.flaky_calls += 1;
                // Fails on two calls out of three, passes on the third.
                if g.flaky_calls.is_multiple_of(3) {
                    json_resp(200, &json!({"ok": true}))
                } else {
                    json_resp(503, &json!({"error": "try again"}))
                }
            }
            ("GET", ["broken"]) => json_resp(500, &json!({"error": "known bug"})),
            ("GET", ["basic"]) => {
                let want = format!("Basic {}", b64(b"admin:s3cret", false));
                if header(req, "authorization").as_deref() == Some(want.as_str()) {
                    json_resp(200, &json!({"user": "admin"}))
                } else {
                    ResponseTemplate::new(401)
                        .insert_header("WWW-Authenticate", "Basic realm=\"showcase\"")
                }
            }
            ("GET", ["apikey"]) => {
                if header(req, "x-api-key").as_deref() == Some("showcase-key-123") {
                    json_resp(200, &json!({"ok": true}))
                } else {
                    json_resp(401, &json!({"error": "bad key"}))
                }
            }
            ("GET", ["jwt-echo"]) => match header(req, "authorization") {
                Some(h) if h.starts_with("Bearer ") => {
                    json_resp(200, &json!({"token": h.trim_start_matches("Bearer ")}))
                }
                _ => unauthorized(),
            },
            ("POST", ["echo"]) => {
                self.inner.lock().unwrap().echoes.push(body.clone());
                json_resp(200, &body)
            }
            ("POST", ["events"]) => {
                let e = body["event"].as_str().unwrap_or("?").to_owned();
                self.inner.lock().unwrap().events.push(e);
                json_resp(200, &json!({"ok": true}))
            }
            ("POST", ["tenants"]) => {
                let mut g = self.inner.lock().unwrap();
                g.seq += 1;
                let id = format!("t-{}", g.seq);
                let name = body["name"].as_str().unwrap_or("").to_owned();
                g.tenants.insert(id.clone(), name.clone());
                json_resp(201, &json!({"id": id, "name": name}))
            }
            ("GET", ["tenants", id]) => match self.inner.lock().unwrap().tenants.get(*id) {
                Some(name) => json_resp(200, &json!({"id": id, "name": name})),
                None => json_resp(404, &json!({"error": "no such tenant"})),
            },
            ("DELETE", ["tenants", id]) => {
                let mut g = self.inner.lock().unwrap();
                if g.tenants.remove(*id).is_some() {
                    g.tenants_deleted += 1;
                }
                ResponseTemplate::new(204)
            }
            ("POST", ["signup"]) => self.signup(req),
            ("POST", ["verify"]) => {
                if body["code"] == MAIL_CODE {
                    json_resp(200, &json!({"verified": true}))
                } else {
                    json_resp(400, &json!({"verified": false}))
                }
            }
            ("POST", ["graphql"]) => self.graphql(req),
            ("GET", ["cookie", "set"]) => json_resp(200, &json!({"ok": true}))
                .insert_header("Set-Cookie", "session=abc123; Path=/"),
            ("GET", ["cookie", "check"]) => {
                if header(req, "cookie").is_some_and(|c| c.contains("session=abc123")) {
                    json_resp(200, &json!({"session": "abc123"}))
                } else {
                    unauthorized()
                }
            }
            ("GET", ["widgets", "7"]) => json_resp(200, &json!({"id": 7, "name": "sprocket"})),
            _ => json_resp(404, &json!({"error": "no such route"})),
        }
    }
}

// ---------------------------------------------------------------------------
// A tiny DNS responder (A for api.example.test, MX for example.test)
// ---------------------------------------------------------------------------

fn name_wire(name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for l in name.trim_end_matches('.').split('.') {
        out.push(l.len() as u8);
        out.extend_from_slice(l.as_bytes());
    }
    out.push(0);
    out
}

fn rr(rtype: u16, ttl: u32, rdata: &[u8]) -> Vec<u8> {
    let mut v = vec![0xC0, 0x0C];
    v.extend_from_slice(&rtype.to_be_bytes());
    v.extend_from_slice(&1u16.to_be_bytes());
    v.extend_from_slice(&ttl.to_be_bytes());
    v.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    v.extend_from_slice(rdata);
    v
}

fn dns_answer(qname: &str, qtype: u16) -> Option<Vec<Vec<u8>>> {
    match (qname, qtype) {
        ("api.example.test", 1) => Some(vec![
            rr(1, 300, &[192, 0, 2, 7]),
            rr(1, 120, &[192, 0, 2, 8]),
        ]),
        ("example.test", 15) => {
            let mut d = 10u16.to_be_bytes().to_vec();
            d.extend(name_wire("mail.example.test"));
            Some(vec![rr(15, 3600, &d)])
        }
        _ => None,
    }
}

fn dns_respond(q: &[u8]) -> Option<Vec<u8>> {
    if q.len() < 12 {
        return None;
    }
    let mut i = 12;
    let mut labels = Vec::new();
    while *q.get(i)? != 0 {
        let l = q[i] as usize;
        labels.push(String::from_utf8_lossy(q.get(i + 1..i + 1 + l)?).into_owned());
        i += l + 1;
    }
    let qend = i + 1 + 4;
    let qtype = u16::from_be_bytes([*q.get(i + 1)?, *q.get(i + 2)?]);
    let ans = dns_answer(&labels.join("."), qtype);
    let mut out = q[..2].to_vec();
    let rcode = if ans.is_none() { 3 } else { 0 };
    out.extend_from_slice(&[0x81, 0x80 | rcode, 0, 1]);
    out.extend_from_slice(&(ans.as_ref().map_or(0, Vec::len) as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(q.get(12..qend)?);
    for a in ans.unwrap_or_default() {
        out.extend(a);
    }
    Some(out)
}

fn fake_dns() -> String {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        while let Ok((n, from)) = sock.recv_from(&mut buf) {
            if let Some(r) = dns_respond(&buf[..n]) {
                let _ = sock.send_to(&r, from);
            }
        }
    });
    addr.to_string()
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn showcase_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/showcase")
}

struct Ctx {
    base: String,
    dns: String,
    closed_port: u16,
    reports: PathBuf,
}

impl Ctx {
    fn rigel(&self, args: &[&str]) -> Output {
        rigel_isolated()
            .args(args)
            .env("RIGEL_TRUST", "1")
            .env_remove("RIGEL_SECRET_DB_PASSWORD")
            .output()
            .unwrap()
    }

    /// `rigel run examples/showcase --env local ...` with reports in `tag.*`.
    fn run(&self, tag: &str, extra: &[&str]) -> (Output, Value) {
        let dir = showcase_dir();
        let dir = dir.to_str().unwrap();
        let rep = |ext: &str| {
            self.reports
                .join(format!("{tag}.{ext}"))
                .to_string_lossy()
                .into_owned()
        };
        let (json_p, junit_p, md_p, html_p) = (rep("json"), rep("xml"), rep("md"), rep("html"));
        let app_port = self.base.rsplit(':').next().unwrap().to_owned();
        let kv = [
            format!("base={}", self.base),
            format!("app_port={app_port}"),
            format!("closed_port={}", self.closed_port),
            format!("dns_resolver={}", self.dns),
        ];
        let mut args: Vec<&str> = vec![
            "run",
            dir,
            "--environment",
            "local",
            "--trust",
            "--no-interactive",
            "-r",
            "cli",
            "-r",
            "json",
            "-r",
            "junit",
            "-r",
            "markdown",
            "-r",
            "html",
            "--report-json",
            &json_p,
            "--report-junit",
            &junit_p,
            "--report-markdown",
            &md_p,
            "--report-html",
            &html_p,
        ];
        for k in &kv {
            args.push("--env-var");
            args.push(k);
        }
        args.extend_from_slice(extra);
        let out = self.rigel(&args);
        let report = std::fs::read_to_string(&json_p)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        if let Ok(keep) = std::env::var("SHOWCASE_KEEP") {
            let keep = PathBuf::from(keep);
            std::fs::create_dir_all(&keep).unwrap();
            for ext in ["json", "xml", "md", "html"] {
                let _ = std::fs::copy(rep(ext), keep.join(format!("{tag}.{ext}")));
            }
            let _ = std::fs::write(keep.join(format!("{tag}.stdout.txt")), &out.stdout);
            let _ = std::fs::write(keep.join(format!("{tag}.stderr.txt")), &out.stderr);
        }
        (out, report)
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn failed_tests(report: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for r in report["results"].as_array().into_iter().flatten() {
        // Quarantined failures are reported but do not count as failures.
        if r["quarantined"] == true {
            continue;
        }
        for t in r["tests"].as_array().into_iter().flatten() {
            if t["status"] == "failed" {
                out.push(format!("{}: {} -> {}", r["name"], t["name"], t["error"]));
            }
        }
    }
    out
}

fn passed_count(report: &Value) -> usize {
    report["results"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|r| r["tests"].as_array().into_iter().flatten())
        .filter(|t| t["status"] == "passed")
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn showcase_runs_every_kind_of_test() {
    let app = std::sync::Arc::new(App::default());
    let server = MockServer::start().await;
    struct Shared(std::sync::Arc<App>);
    impl Respond for Shared {
        fn respond(&self, r: &Request) -> ResponseTemplate {
            self.0.respond(r)
        }
    }
    Mock::given(any())
        .respond_with(Shared(app.clone()))
        .mount(&server)
        .await;

    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let reports = tempfile::tempdir().unwrap();
    let ctx = std::sync::Arc::new(Ctx {
        base: server.uri(),
        dns: fake_dns(),
        closed_port,
        reports: reports.path().to_path_buf(),
    });

    let ctx2 = ctx.clone();
    tokio::task::spawn_blocking(move || scenario(&ctx2, &app))
        .await
        .unwrap();
}

fn scenario(ctx: &Ctx, app: &App) {
    let dir = showcase_dir();
    let dir_s = dir.to_str().unwrap().to_owned();
    let before = dir.join("scripts/before-all.js");
    let after = dir.join("scripts/after-all.js");

    // ---- 1. The whole collection: every folder, with capture, hooks and a seed.
    let (out, report) = ctx.run(
        "full",
        &[
            "--capture",
            "--smtp",
            "127.0.0.1:0",
            "--http",
            "127.0.0.1:0",
            "--seed",
            "42",
            "--before-all",
            before.to_str().unwrap(),
            "--after-all",
            after.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "full run failed:\n{}\n{:?}",
        text(&out),
        failed_tests(&report)
    );
    assert_eq!(
        failed_tests(&report),
        Vec::<String>::new(),
        "{}",
        text(&out)
    );
    let stats = &report["stats"];
    assert_eq!(stats["requests_failed"], 0, "{stats}");
    assert_eq!(stats["hooks_failed"], 0, "{stats}");
    assert_eq!(
        stats["requests_flaky"], 1,
        "exactly one flaky request: {stats}"
    );
    // 06/04-quarantine plus the four requests of 99-failures-demo.
    assert_eq!(stats["requests_quarantined"], 5, "{stats}");
    assert!(
        passed_count(&report) >= 100,
        "passed: {}",
        passed_count(&report)
    );
    for f in [
        "01-basics",
        "02-schema",
        "03-chaining",
        "04-data-driven",
        "05-hooks-fixtures",
        "06-resilience",
        "07-auth",
        "08-end-to-end",
        "09-infrastructure",
        "10-database",
        "11-graphql-cookies-more",
        "12-mock",
        "99-failures-demo",
    ] {
        assert!(
            report["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["path"].as_str().is_some_and(|p| p.starts_with(f))),
            "folder {f} did not run"
        );
    }
    // Reports exist on disk.
    for ext in ["json", "xml", "md", "html"] {
        assert!(ctx.reports.join(format!("full.{ext}")).is_file());
    }

    // Hook order, seen from the app's side.
    {
        let g = app.inner.lock().unwrap();
        assert_eq!(
            g.events,
            [
                "before-all",
                "collection-setup",
                "folder-setup",
                "folder-teardown",
                "collection-teardown",
                "after-all"
            ],
            "hooks ran out of order"
        );
        assert!(g.tenants.is_empty(), "teardown must delete the tenant");
        assert_eq!(g.tenants_deleted, 1);
    }

    // ---- 2. Same seed, same fake data; another seed, other data.
    let fake_people = |app: &App| -> Vec<Value> {
        app.inner
            .lock()
            .unwrap()
            .echoes
            .iter()
            .filter(|e| e.get("signup_mail").is_some())
            .map(|e| {
                let mut e = e.clone();
                e.as_object_mut().unwrap().remove("signup_mail"); // contains the run id
                e
            })
            .collect()
    };
    let seed42 = fake_people(app);
    assert_eq!(seed42.len(), 1);
    // (Each request draws from its own stream, so compare like with like: the
    // same folder run twice. The full run above used a different position.)
    for (tag, seed) in [("seed42", "42"), ("seed42-again", "42"), ("seed43", "43")] {
        let (o, _) = ctx.run(tag, &["--folder", "05-hooks-fixtures", "--seed", seed]);
        assert!(o.status.success(), "{}", text(&o));
    }
    let people = fake_people(app);
    assert_eq!(people.len(), 4);
    assert_eq!(people[1], people[2], "same seed must reproduce the data");
    assert_ne!(people[1], people[3], "a different seed must differ");

    // ---- 3. Data-driven: one iteration per CSV / JSON row.
    let csv = dir.join("data/users.csv");
    let (o, r) = ctx.run(
        "data-csv",
        &["--folder", "04-data-driven", "-d", csv.to_str().unwrap()],
    );
    assert!(o.status.success(), "{}", text(&o));
    let iters: HashSet<u64> = r["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["iteration"].as_u64().unwrap())
        .collect();
    assert_eq!(iters.len(), 3, "one iteration per CSV row");
    let json_file = dir.join("data/users.json");
    let (o, r) = ctx.run(
        "data-json",
        &[
            "--folder",
            "04-data-driven",
            "-d",
            json_file.to_str().unwrap(),
        ],
    );
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        r["results"].as_array().unwrap().len(),
        4,
        "2 rows x 2 requests"
    );

    // ---- 4. Quarantine and retries can be turned into hard failures.
    let (o, _) = ctx.run(
        "no-quarantine",
        &["--folder", "06-resilience", "--no-quarantine"],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));

    // ---- 5. The intentionally failing folder: what failures look like.
    let (o, r) = ctx.run(
        "failures-demo",
        &["--folder", "99-failures-demo", "--no-quarantine"],
    );
    assert_eq!(
        o.status.code(),
        Some(1),
        "failures must exit 1:\n{}",
        text(&o)
    );
    let failed = failed_tests(&r);
    assert_eq!(failed.len(), 5, "{failed:#?}");
    assert!(text(&o).contains("expects 201"), "{}", text(&o));
    let html = std::fs::read_to_string(ctx.reports.join("failures-demo.html")).unwrap();
    assert!(html.contains("Wrong status code"));
    let junit = std::fs::read_to_string(ctx.reports.join("failures-demo.xml")).unwrap();
    assert!(junit.contains("<failure"), "JUnit must contain failures");

    // ---- 6. `rigel test auth`: generated negative auth tests.
    // `test auth` takes an environment name or file; use a copy of `local` pointing at the fake app.
    let env_text = std::fs::read_to_string(dir.join("environments/local.toml"))
        .unwrap()
        .replace("http://127.0.0.1:3000", &ctx.base);
    let env_file = ctx.reports.join("user-a.toml");
    std::fs::write(&env_file, env_text).unwrap();
    let o = ctx.rigel(&[
        "test",
        "auth",
        &dir_s,
        "--as",
        env_file.to_str().unwrap(),
        "--wrong-scope-token",
        "showcase-readonly-token",
        "--folder",
        "07-auth/01-bearer.req.toml",
        "--report-json",
        ctx.reports.join("auth.json").to_str().unwrap(),
        "--report-junit",
        ctx.reports.join("auth.xml").to_str().unwrap(),
        "--report-markdown",
        ctx.reports.join("auth.md").to_str().unwrap(),
        "--report-html",
        ctx.reports.join("auth.html").to_str().unwrap(),
    ]);
    eprintln!("---- rigel test auth ----\n{}", text(&o));
    if let Ok(keep) = std::env::var("SHOWCASE_KEEP") {
        let keep = PathBuf::from(keep);
        std::fs::create_dir_all(&keep).unwrap();
        for ext in ["json", "xml", "md", "html"] {
            let _ = std::fs::copy(
                ctx.reports.join(format!("auth.{ext}")),
                keep.join(format!("auth.{ext}")),
            );
        }
        let _ = std::fs::write(keep.join("auth.stdout.txt"), &o.stdout);
    }
    assert!(
        o.status.success(),
        "negative auth variants must be refused:\n{}",
        text(&o)
    );

    // ---- 6b. `rigel mock`: the saved example in 12-mock is served as a mock.
    let mut mock = rigel_isolated()
        .args(["mock", &dir_s, "--port", "0"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(mock.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let mock_base = line.trim().rsplit(' ').next().unwrap().to_owned();
    assert!(mock_base.starts_with("http://"), "mock said: {line}");
    let (o, r) = ctx.run(
        "mock",
        &[
            "--folder",
            "12-mock",
            "--env-var",
            &format!("base={mock_base}"),
        ],
    );
    let _ = mock.kill();
    let _ = mock.wait();
    assert!(o.status.success(), "mock run failed:\n{}", text(&o));
    assert_eq!(failed_tests(&r), Vec::<String>::new());
    assert_eq!(r["stats"]["requests"], 1);

    // ---- 7. `rigel db`: seed a SQLite file, query it, compare with the API.
    let db_file = ctx.reports.join("showcase.db");
    let db_var = format!("db_file={}", db_file.display());
    // One statement list per file: the schema first, then the data.
    for file in ["db/schema.sql", "db/seed.sql"] {
        let sql = dir.join(file);
        let o = ctx.rigel(&[
            "db",
            "query",
            &dir_s,
            "local",
            "-e",
            "local",
            "--env-var",
            &db_var,
            "--file",
            sql.to_str().unwrap(),
            "--allow-writes",
        ]);
        assert!(o.status.success(), "{file} failed: {}", text(&o));
    }
    let o = ctx.rigel(&[
        "--json",
        "db",
        "query",
        &dir_s,
        "local",
        "-e",
        "local",
        "--env-var",
        &db_var,
        "--sql",
        "SELECT id, name, role FROM users ORDER BY id",
    ]);
    assert!(o.status.success(), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    // The same names the API serves (what 10-database/01 asserts over HTTP).
    let names: Vec<&str> = v["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Ada", "Grace", "Linus"]);
    // A write without --allow-writes is refused.
    let o = ctx.rigel(&[
        "db",
        "query",
        &dir_s,
        "local",
        "-e",
        "local",
        "--env-var",
        &db_var,
        "--sql",
        "DELETE FROM users",
    ]);
    assert!(!o.status.success(), "writes must be refused by default");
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
