//! A local forward proxy that records what the app under test sends out.
//!
//! Point the app's `HTTP_PROXY` / `HTTPS_PROXY` at it. Plain HTTP requests are
//! forwarded and recorded in full (request and response). HTTPS arrives as a
//! `CONNECT` tunnel: the proxy cannot read inside it (there is no
//! man-in-the-middle certificate), so it records the host, port and byte counts
//! only. Per-host [`HostRule`]s can pass, block, delay or answer a host
//! themselves. It binds loopback only unless told otherwise, because an open
//! proxy relays for anyone who can reach it.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;

/// Entries kept in the log; the oldest are dropped.
const MAX_ENTRIES: usize = 2000;
/// Largest request or response head accepted, in bytes.
const MAX_HEAD: usize = 64 * 1024;
/// Largest request body forwarded, in bytes.
const MAX_REQ_BODY: usize = 16 * 1024 * 1024;
/// Largest body kept in the log, in bytes.
const MAX_LOGGED_BODY: usize = 256 * 1024;
/// Upstream connect timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// What to do with requests for a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostAction {
    /// Forward normally (useful to exempt a host from a broader rule).
    Pass,
    /// Refuse with this status (default 403) and an empty body.
    Block(u16),
    /// Wait this long, then forward.
    Delay(Duration),
    /// Answer with this status and body without contacting the host.
    Respond(u16, String),
}

/// A per-host rule; the first matching rule wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRule {
    /// `example.com`, `*.example.com` (any subdomain) or `*` (everything).
    pub host: String,
    /// What to do.
    pub action: HostAction,
}

impl HostRule {
    /// Does the rule cover `host` (case-insensitive, port ignored)?
    pub fn matches(&self, host: &str) -> bool {
        let pat = self.host.to_ascii_lowercase();
        let host = host.to_ascii_lowercase();
        if pat == "*" {
            return true;
        }
        match pat.strip_prefix("*.") {
            Some(suffix) => host.ends_with(&format!(".{suffix}")),
            None => pat == host,
        }
    }

    /// One-line description for lists.
    pub fn describe(&self) -> String {
        let what = match &self.action {
            HostAction::Pass => "pass".to_owned(),
            HostAction::Block(s) => format!("block ({s})"),
            HostAction::Delay(d) => format!("delay {} ms", d.as_millis()),
            HostAction::Respond(s, _) => format!("respond {s}"),
        };
        format!("{} = {what}", self.host)
    }

    /// Parse `HOST=pass|block[:STATUS]|delay:MS|respond:STATUS[:BODY]`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let bad = |why: &str| {
            format!(
                "rule {spec:?}: {why} (expected HOST=pass|block[:STATUS]|delay:MS|respond:STATUS[:BODY])"
            )
        };
        let (host, rhs) = spec.split_once('=').ok_or_else(|| bad("missing `=`"))?;
        let host = host.trim();
        if host.is_empty() {
            return Err(bad("empty host"));
        }
        let (kind, arg) = rhs.split_once(':').unwrap_or((rhs, ""));
        let num = |s: &str| s.trim().parse::<u64>().map_err(|_| bad("bad number"));
        let action = match kind.trim() {
            "pass" => HostAction::Pass,
            "block" => HostAction::Block(if arg.is_empty() {
                403
            } else {
                num(arg)? as u16
            }),
            "delay" => HostAction::Delay(Duration::from_millis(num(arg)?)),
            "respond" => {
                let (status, body) = arg.split_once(':').unwrap_or((arg, ""));
                HostAction::Respond(num(status)? as u16, body.to_owned())
            }
            _ => return Err(bad("unknown action")),
        };
        Ok(Self {
            host: host.to_owned(),
            action,
        })
    }
}

/// What kind of traffic an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A plain HTTP request, recorded in full.
    Http,
    /// An HTTPS `CONNECT` tunnel; only host and byte counts are known.
    Tunnel,
}

/// One recorded exchange.
#[derive(Debug, Clone)]
pub struct Entry {
    /// Sequence number, starting at 1.
    pub id: u64,
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
    /// HTTP or tunnel.
    pub kind: Kind,
    /// Request method (`CONNECT` for tunnels).
    pub method: String,
    /// Full URL (`host:port` for tunnels).
    pub url: String,
    /// Host name.
    pub host: String,
    /// Status returned to the client (0 when none).
    pub status: u16,
    /// Request headers.
    pub req_headers: Vec<(String, String)>,
    /// Request body (lossy UTF-8, capped).
    pub req_body: String,
    /// Response headers.
    pub resp_headers: Vec<(String, String)>,
    /// Response body (lossy UTF-8, capped).
    pub resp_body: String,
    /// Bytes sent upstream.
    pub bytes_up: u64,
    /// Bytes received from upstream.
    pub bytes_down: u64,
    /// Wall time in milliseconds.
    pub duration_ms: u64,
    /// The rule that applied, if any.
    pub rule: Option<String>,
    /// Why the exchange failed, if it did.
    pub error: Option<String>,
    /// Still in flight: listed when it starts, filled in when it completes.
    pub pending: bool,
}

/// The shared log and rules of one proxy.
#[derive(Debug)]
pub struct ProxyState {
    entries: Mutex<VecDeque<Entry>>,
    rules: Mutex<Vec<HostRule>>,
    seq: AtomicU64,
    tx: broadcast::Sender<u64>,
}

impl ProxyState {
    fn new(rules: Vec<HostRule>) -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(VecDeque::new()),
            rules: Mutex::new(rules),
            seq: AtomicU64::new(0),
            tx: broadcast::channel(256).0,
        })
    }

    /// A stream of entry ids as they are recorded (lagging receivers should just re-list).
    pub fn subscribe(&self) -> broadcast::Receiver<u64> {
        self.tx.subscribe()
    }

    /// All entries in the order they started, oldest first. An exchange is
    /// listed (as `pending`) when it starts and updated in place when it ends.
    pub fn entries(&self) -> Vec<Entry> {
        self.entries
            .lock()
            .map(|e| e.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Forget every entry.
    pub fn clear(&self) {
        if let Ok(mut e) = self.entries.lock() {
            e.clear();
        }
    }

    /// Replace the host rules (takes effect on the next request).
    pub fn set_rules(&self, rules: Vec<HostRule>) {
        if let Ok(mut r) = self.rules.lock() {
            *r = rules;
        }
    }

    /// The current host rules.
    pub fn rules(&self) -> Vec<HostRule> {
        self.rules.lock().map(|r| r.clone()).unwrap_or_default()
    }

    fn rule_for(&self, host: &str) -> Option<HostRule> {
        self.rules
            .lock()
            .ok()?
            .iter()
            .find(|r| r.matches(host))
            .cloned()
    }

    /// List `e` as started (pending) and give it its id.
    fn begin(&self, e: &mut Entry) {
        e.id = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        e.pending = true;
        if let Ok(mut q) = self.entries.lock() {
            if q.len() >= MAX_ENTRIES {
                q.pop_front();
            }
            q.push_back(e.clone());
        }
        let _ = self.tx.send(e.id);
    }

    /// Replace the started entry with its completed form, in place. An entry
    /// cleared or evicted meanwhile stays gone.
    fn finish(&self, mut e: Entry) {
        e.pending = false;
        let id = e.id;
        if let Ok(mut q) = self.entries.lock()
            && let Some(slot) = q.iter_mut().rev().find(|x| x.id == id)
        {
            *slot = e;
        }
        let _ = self.tx.send(id);
    }
}

/// A running proxy; dropping it stops listening.
pub struct Proxy {
    /// The bound address.
    pub addr: SocketAddr,
    /// Log and rules.
    pub state: Arc<ProxyState>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Proxy {
    /// Bind `addr` and start proxying. Refuses a non-loopback address unless `allow_remote`.
    pub async fn start(
        addr: SocketAddr,
        rules: Vec<HostRule>,
        allow_remote: bool,
    ) -> anyhow::Result<Self> {
        if !addr.ip().is_loopback() && !allow_remote {
            anyhow::bail!(
                "refusing to bind {addr}: an open proxy relays for anyone who can reach it; \
                 allow a non-loopback address explicitly"
            );
        }
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let state = ProxyState::new(rules);
        let st = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let st = st.clone();
                tokio::spawn(async move {
                    let _ = serve_conn(sock, st).await;
                });
            }
        });
        Ok(Self { addr, state, task })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A request head: first line and headers.
struct Head {
    line: String,
    headers: Vec<(String, String)>,
    /// Bytes after the blank line already read.
    rest: Vec<u8>,
}

fn find(buf: &[u8], pat: &[u8]) -> Option<usize> {
    buf.windows(pat.len()).position(|w| w == pat)
}

async fn read_head(s: &mut TcpStream) -> std::io::Result<Option<Head>> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            let text = String::from_utf8_lossy(&buf[..i]).into_owned();
            let mut lines = text.split("\r\n");
            let line = lines.next().unwrap_or("").to_owned();
            let headers = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                .collect();
            return Ok(Some(Head {
                line,
                headers,
                rest: buf[i + 4..].to_vec(),
            }));
        }
        if buf.len() > MAX_HEAD {
            return Err(std::io::Error::other("header too large"));
        }
        let n = s.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(&b[..b.len().min(MAX_LOGGED_BODY)]).into_owned()
}

/// Decode a chunked body (best effort, for the log only).
fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = find(b, b"\r\n") {
        let size = usize::from_str_radix(
            String::from_utf8_lossy(&b[..i])
                .split(';')
                .next()
                .unwrap_or("")
                .trim(),
            16,
        )
        .unwrap_or(0);
        if size == 0 || b.len() < i + 2 + size {
            break;
        }
        out.extend_from_slice(&b[i + 2..i + 2 + size]);
        b = &b[(i + 2 + size + 2).min(b.len())..];
    }
    out
}

async fn reply(s: &mut TcpStream, status: u16, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{body}",
        reason(status),
        body.len()
    );
    let _ = s.write_all(msg.as_bytes()).await;
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

fn blank(kind: Kind, method: &str, url: &str, host: &str) -> Entry {
    Entry {
        id: 0,
        at_ms: now_ms(),
        kind,
        method: method.to_owned(),
        url: url.to_owned(),
        host: host.to_owned(),
        status: 0,
        req_headers: vec![],
        req_body: String::new(),
        resp_headers: vec![],
        resp_body: String::new(),
        bytes_up: 0,
        bytes_down: 0,
        duration_ms: 0,
        rule: None,
        error: None,
        pending: false,
    }
}

async fn serve_conn(mut client: TcpStream, st: Arc<ProxyState>) -> std::io::Result<()> {
    let started = Instant::now();
    let Some(head) = read_head(&mut client).await? else {
        return Ok(());
    };
    let mut parts = head.line.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or("").to_owned(),
        parts.next().unwrap_or("").to_owned(),
    );
    if method.eq_ignore_ascii_case("CONNECT") {
        return tunnel(client, st, &target, started).await;
    }
    let Ok(url) = url::Url::parse(&target) else {
        reply(
            &mut client,
            400,
            "this is a forward proxy: send absolute-form requests",
        )
        .await;
        return Ok(());
    };
    let host = url.host_str().unwrap_or("").to_owned();
    let port = url.port_or_known_default().unwrap_or(80);
    let mut e = blank(Kind::Http, &method, url.as_str(), &host);
    e.req_headers = head.headers.clone();

    // Request body by Content-Length.
    let want: usize = header(&head.headers, "content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if want > MAX_REQ_BODY {
        reply(&mut client, 413, "request body too large for the proxy").await;
        return Ok(());
    }
    let mut body = head.rest.clone();
    while body.len() < want {
        let mut chunk = vec![0u8; (want - body.len()).min(64 * 1024)];
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(want);
    e.req_body = text(&body);
    e.bytes_up = body.len() as u64;
    st.begin(&mut e);

    if let Some(r) = st.rule_for(&host) {
        e.rule = Some(r.describe());
        match r.action {
            HostAction::Block(code) => {
                reply(&mut client, code, "blocked by a Rigel proxy rule").await;
                e.status = code;
                e.duration_ms = started.elapsed().as_millis() as u64;
                st.finish(e);
                return Ok(());
            }
            HostAction::Respond(code, text_body) => {
                reply(&mut client, code, &text_body).await;
                e.status = code;
                e.resp_body = text_body;
                e.duration_ms = started.elapsed().as_millis() as u64;
                st.finish(e);
                return Ok(());
            }
            HostAction::Delay(d) => tokio::time::sleep(d).await,
            HostAction::Pass => {}
        }
    }

    // Forward: origin-form request, one exchange per connection.
    let mut path = url.path().to_owned();
    if let Some(q) = url.query() {
        path.push('?');
        path.push_str(q);
    }
    let mut out = format!("{method} {path} HTTP/1.1\r\n");
    let mut has_host = false;
    for (k, v) in &head.headers {
        let l = k.to_ascii_lowercase();
        if l.starts_with("proxy-") || l == "connection" || l == "keep-alive" {
            continue;
        }
        has_host |= l == "host";
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_host {
        out.push_str(&format!("Host: {}\r\n", url.authority()));
    }
    out.push_str("Connection: close\r\n\r\n");

    let result = async {
        let mut up =
            tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), port)))
                .await
                .map_err(|_| std::io::Error::other("connect timed out"))??;
        up.write_all(out.as_bytes()).await?;
        up.write_all(&body).await?;
        let mut resp = Vec::new();
        up.read_to_end(&mut resp).await?;
        Ok::<_, std::io::Error>(resp)
    }
    .await;
    match result {
        Ok(resp) => {
            let _ = client.write_all(&resp).await;
            e.bytes_down = resp.len() as u64;
            if let Some(i) = find(&resp, b"\r\n\r\n") {
                let head_text = String::from_utf8_lossy(&resp[..i]).into_owned();
                let mut lines = head_text.split("\r\n");
                e.status = lines
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                e.resp_headers = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                    .collect();
                let raw = &resp[i + 4..];
                let chunked = header(&e.resp_headers, "transfer-encoding")
                    .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
                e.resp_body = if chunked {
                    text(&dechunk(raw))
                } else {
                    text(raw)
                };
            }
        }
        Err(err) => {
            reply(
                &mut client,
                502,
                &format!("proxy could not reach {host}: {err}"),
            )
            .await;
            e.status = 502;
            e.error = Some(err.to_string());
        }
    }
    e.duration_ms = started.elapsed().as_millis() as u64;
    st.finish(e);
    Ok(())
}

async fn tunnel(
    mut client: TcpStream,
    st: Arc<ProxyState>,
    target: &str,
    started: Instant,
) -> std::io::Result<()> {
    let (host, port) = match target.rsplit_once(':') {
        Some((h, p)) => (h.to_owned(), p.parse::<u16>().unwrap_or(443)),
        None => (target.to_owned(), 443),
    };
    let mut e = blank(Kind::Tunnel, "CONNECT", target, &host);
    st.begin(&mut e);
    if let Some(r) = st.rule_for(&host) {
        e.rule = Some(r.describe());
        match r.action {
            HostAction::Block(code) | HostAction::Respond(code, _) => {
                reply(&mut client, code, "blocked by a Rigel proxy rule").await;
                e.status = code;
                e.duration_ms = started.elapsed().as_millis() as u64;
                st.finish(e);
                return Ok(());
            }
            HostAction::Delay(d) => tokio::time::sleep(d).await,
            HostAction::Pass => {}
        }
    }
    let up = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), port))).await;
    let mut up = match up {
        Ok(Ok(s)) => s,
        Ok(Err(err)) => {
            reply(&mut client, 502, &format!("cannot reach {host}: {err}")).await;
            e.status = 502;
            e.error = Some(err.to_string());
            e.duration_ms = started.elapsed().as_millis() as u64;
            st.finish(e);
            return Ok(());
        }
        Err(_) => {
            reply(&mut client, 504, "connect timed out").await;
            e.status = 504;
            e.error = Some("connect timed out".into());
            e.duration_ms = started.elapsed().as_millis() as u64;
            st.finish(e);
            return Ok(());
        }
    };
    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    e.status = 200;
    match tokio::io::copy_bidirectional(&mut client, &mut up).await {
        Ok((a, b)) => {
            e.bytes_up = a;
            e.bytes_down = b;
        }
        Err(err) => e.error = Some(err.to_string()),
    }
    e.duration_ms = started.elapsed().as_millis() as u64;
    st.finish(e);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn proxy(rules: Vec<HostRule>) -> Proxy {
        Proxy::start("127.0.0.1:0".parse().unwrap(), rules, false)
            .await
            .unwrap()
    }

    /// The log once it holds `n` entries and none is still in flight.
    async fn settled(p: &Proxy, n: usize) -> Vec<Entry> {
        let t = Instant::now();
        loop {
            let log = p.state.entries();
            if log.len() >= n && log.iter().all(|e| !e.pending) {
                return log;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "log never settled");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn client(p: &Proxy) -> reqwest::Client {
        reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(format!("http://{}", p.addr)).unwrap())
            .build()
            .unwrap()
    }

    #[test]
    fn rule_matching_and_parsing() {
        let r = HostRule::parse("*.example.com=block:451").unwrap();
        assert_eq!(r.action, HostAction::Block(451));
        assert!(r.matches("api.example.com"));
        assert!(!r.matches("example.com"));
        assert!(HostRule::parse("*=pass").unwrap().matches("anything"));
        assert_eq!(
            HostRule::parse("a.io=respond:200:hi").unwrap().action,
            HostAction::Respond(200, "hi".into())
        );
        assert!(HostRule::parse("a.io=delay").is_err());
        assert!(HostRule::parse("nonsense").is_err());
    }

    #[tokio::test]
    async fn forwards_and_records_http() {
        let origin = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/orders"))
            .respond_with(ResponseTemplate::new(201).set_body_string("{\"id\":1}"))
            .mount(&origin)
            .await;
        let p = proxy(vec![]).await;
        let r = client(&p)
            .post(format!("{}/orders?x=1", origin.uri()))
            .header("x-trace", "t1")
            .body("sku-1")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201);
        assert_eq!(r.text().await.unwrap(), "{\"id\":1}");
        let e = settled(&p, 1).await.pop().unwrap();
        assert_eq!(
            (e.kind, e.method.as_str(), e.status),
            (Kind::Http, "POST", 201)
        );
        assert!(e.url.ends_with("/orders?x=1"), "{}", e.url);
        assert_eq!(e.req_body, "sku-1");
        assert_eq!(e.resp_body, "{\"id\":1}");
        assert!(
            e.req_headers
                .iter()
                .any(|(k, v)| k == "x-trace" && v == "t1")
        );
    }

    #[tokio::test]
    async fn entries_keep_start_order_and_update_in_place() {
        let origin = MockServer::start().await;
        Mock::given(path("/slow"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("slow")
                    .set_delay(Duration::from_millis(600)),
            )
            .mount(&origin)
            .await;
        Mock::given(path("/fast"))
            .respond_with(ResponseTemplate::new(200).set_body_string("fast"))
            .mount(&origin)
            .await;
        let p = proxy(vec![]).await;
        let c = client(&p);
        let slow = tokio::spawn({
            let c = c.clone();
            let url = format!("{}/slow", origin.uri());
            async move { c.get(url).send().await.unwrap().text().await.unwrap() }
        });
        // The slow exchange is listed as soon as it starts.
        let t = Instant::now();
        while p.state.entries().is_empty() {
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "slow request never listed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let first = p.state.entries();
        assert!(first[0].pending && first[0].url.ends_with("/slow"));
        let fast = c
            .get(format!("{}/fast", origin.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(fast.text().await.unwrap(), "fast");
        assert_eq!(slow.await.unwrap(), "slow");
        // Let the proxy record the completions.
        let t = Instant::now();
        while p.state.entries().iter().any(|e| e.pending) {
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "entries stayed pending"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let log = p.state.entries();
        let urls: Vec<&str> = log
            .iter()
            .map(|e| e.url.rsplit('/').next().unwrap())
            .collect();
        // Start order, though the slow one completed last.
        assert_eq!(urls, ["slow", "fast"]);
        assert_eq!(log[0].id, first[0].id, "updated in place, same id");
        assert!(log[0].id < log[1].id && log[0].at_ms <= log[1].at_ms);
        assert!(log[0].duration_ms >= 600 && log[0].status == 200);
    }

    #[tokio::test]
    async fn clearing_drops_an_in_flight_entry_for_good() {
        let st = ProxyState::new(vec![]);
        let mut e = blank(Kind::Http, "GET", "http://h/", "h");
        st.begin(&mut e);
        assert_eq!(st.entries().len(), 1);
        st.clear();
        e.status = 200;
        st.finish(e);
        assert!(st.entries().is_empty());
    }

    #[tokio::test]
    async fn rules_block_respond_and_pass() {
        let origin = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("real"))
            .mount(&origin)
            .await;
        let host = url::Url::parse(&origin.uri())
            .unwrap()
            .host_str()
            .unwrap()
            .to_owned();
        let p = proxy(vec![HostRule {
            host: host.clone(),
            action: HostAction::Block(403),
        }])
        .await;
        let c = client(&p);
        let url = format!("{}/x", origin.uri());
        assert_eq!(c.get(&url).send().await.unwrap().status(), 403);
        assert_eq!(origin.received_requests().await.unwrap().len(), 0);
        p.state.set_rules(vec![HostRule {
            host: host.clone(),
            action: HostAction::Respond(418, "teapot".into()),
        }]);
        let r = c.get(&url).send().await.unwrap();
        assert_eq!(
            (r.status().as_u16(), r.text().await.unwrap()),
            (418, "teapot".into())
        );
        p.state.set_rules(vec![HostRule {
            host,
            action: HostAction::Delay(Duration::from_millis(150)),
        }]);
        let t = Instant::now();
        assert_eq!(
            c.get(&url).send().await.unwrap().text().await.unwrap(),
            "real"
        );
        assert!(t.elapsed() >= Duration::from_millis(150));
        let log = settled(&p, 3).await;
        assert_eq!(log.len(), 3);
        assert!(log[0].rule.as_deref().unwrap().contains("block"));
    }

    #[tokio::test]
    async fn tunnels_connect_and_counts_bytes() {
        // A TCP echo server stands in for an HTTPS origin.
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let eaddr = echo.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = echo.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = s.read(&mut buf).await.unwrap();
            s.write_all(&buf[..n]).await.unwrap();
        });
        let p = proxy(vec![]).await;
        let mut c = TcpStream::connect(p.addr).await.unwrap();
        c.write_all(format!("CONNECT {eaddr} HTTP/1.1\r\nHost: {eaddr}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut resp = [0u8; 64];
        let n = c.read(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 200"));
        c.write_all(b"hello").await.unwrap();
        let mut back = [0u8; 5];
        c.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"hello");
        drop(c);
        let mut rx = p.state.subscribe();
        // Listed while open; wait for the completed entry.
        let e = loop {
            if let Some(e) = p.state.entries().pop().filter(|e| !e.pending) {
                break e;
            }
            rx.recv().await.unwrap();
        };
        assert_eq!(
            (e.kind, e.status, e.bytes_up, e.bytes_down),
            (Kind::Tunnel, 200, 5, 5)
        );
    }

    #[tokio::test]
    async fn unreachable_origin_is_a_502() {
        let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = dead.local_addr().unwrap();
        drop(dead);
        let p = proxy(vec![]).await;
        let r = client(&p)
            .get(format!("http://{addr}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 502);
        assert!(settled(&p, 1).await[0].error.is_some());
    }

    #[tokio::test]
    async fn refuses_a_public_bind() {
        let err = Proxy::start("0.0.0.0:0".parse().unwrap(), vec![], false).await;
        assert!(err.is_err());
    }
}
