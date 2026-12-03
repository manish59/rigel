//! A small raw HTTP/1.1 server: every request is recorded byte for byte
//! (headers in arrival order, exact body bytes) and answered by a closure.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::Serve;

/// One received request.
#[derive(Clone, Debug, Default)]
pub struct Req {
    /// `GET`, `POST`, ...
    pub method: String,
    /// Request target exactly as sent (path and query).
    pub target: String,
    /// Path part of the target.
    pub path: String,
    /// Query string without the `?` (raw, still percent-encoded).
    pub query: String,
    /// Headers in arrival order, names as sent.
    pub headers: Vec<(String, String)>,
    /// Exact body bytes (chunked bodies are decoded).
    pub body: Vec<u8>,
    /// True when the TLS peer presented a client certificate.
    pub client_cert: bool,
    /// True when the request arrived over TLS.
    pub tls: bool,
    /// When the request head was fully received.
    pub at: Option<std::time::Instant>,
}

impl Req {
    /// First header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    /// All headers named `name`.
    pub fn headers_named(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }
    /// Decoded query pairs.
    pub fn query_pairs(&self) -> Vec<(String, String)> {
        url::form_urlencoded::parse(self.query.as_bytes())
            .into_owned()
            .collect()
    }
    /// First decoded query value for `key`.
    pub fn q(&self, key: &str) -> Option<String> {
        self.query_pairs()
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
    /// Body as lossy UTF-8.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A response to send.
#[derive(Clone, Debug)]
pub struct Resp {
    /// Status code.
    pub status: u16,
    /// Headers (`Content-Length` is added automatically).
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
    /// Wait this long before answering.
    pub delay: Duration,
    /// Close the connection after the response.
    pub close: bool,
}

impl Resp {
    /// Empty response with `status`.
    pub fn status(status: u16) -> Self {
        Self {
            status,
            headers: vec![],
            body: vec![],
            delay: Duration::ZERO,
            close: false,
        }
    }
    /// 200 with a body and content type.
    pub fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self::status(200)
            .header("Content-Type", content_type)
            .body(body)
    }
    /// 200 with a JSON body.
    pub fn json(v: &serde_json::Value) -> Self {
        Self::ok("application/json", v.to_string())
    }
    /// JSON with a status.
    pub fn json_status(status: u16, v: &serde_json::Value) -> Self {
        Self::status(status)
            .header("Content-Type", "application/json")
            .body(v.to_string())
    }
    /// Add a header.
    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
    /// Set the body.
    pub fn body(mut self, b: impl Into<Vec<u8>>) -> Self {
        self.body = b.into();
        self
    }
    /// Delay the answer.
    pub fn delayed(mut self, d: Duration) -> Self {
        self.delay = d;
        self
    }
}

/// The handler type.
pub type Handler = Arc<dyn Fn(&Req) -> Resp + Send + Sync>;

/// A running HTTP server plus its request log.
pub struct HttpServer {
    server: Serve,
    log: Arc<Mutex<Vec<Req>>>,
    scheme: &'static str,
}

impl HttpServer {
    /// Start a plain-HTTP server answering with `handler`.
    pub fn start(handler: impl Fn(&Req) -> Resp + Send + Sync + 'static) -> Self {
        Self::start_with(Arc::new(handler), None)
    }

    /// Start with an optional TLS acceptor.
    pub fn start_with(handler: Handler, tls: Option<tokio_rustls::TlsAcceptor>) -> Self {
        let log: Arc<Mutex<Vec<Req>>> = Arc::default();
        let l2 = log.clone();
        let scheme = if tls.is_some() { "https" } else { "http" };
        let server = crate::spawn_accept(move |sock| {
            let handler = handler.clone();
            let log = l2.clone();
            let tls = tls.clone();
            async move {
                match tls {
                    None => serve_conn(sock, handler, log, false, false).await,
                    Some(acc) => {
                        let Ok(s) = acc.accept(sock).await else {
                            return;
                        };
                        let cert = s.get_ref().1.peer_certificates().is_some();
                        serve_conn(s, handler, log, true, cert).await
                    }
                }
            }
        });
        Self {
            server,
            log,
            scheme,
        }
    }

    /// `http://127.0.0.1:port` (or `https://`).
    pub fn url(&self) -> String {
        format!("{}://{}", self.scheme, self.server.addr)
    }
    /// `127.0.0.1:port`.
    pub fn hostport(&self) -> String {
        self.server.hostport()
    }
    /// Port.
    pub fn port(&self) -> u16 {
        self.server.port()
    }
    /// Every request received so far.
    pub fn requests(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }
    /// Requests whose path equals `path`.
    pub fn requests_to(&self, path: &str) -> Vec<Req> {
        self.requests()
            .into_iter()
            .filter(|r| r.path == path)
            .collect()
    }
    /// The last request received. Panics when none arrived.
    pub fn last(&self) -> Req {
        self.requests()
            .pop()
            .expect("the server received no request")
    }
    /// Forget the log.
    pub fn clear(&self) {
        self.log.lock().unwrap().clear();
    }
}

async fn read_head<S: AsyncRead + Unpin>(s: &mut S, buf: &mut Vec<u8>) -> Option<usize> {
    loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            return Some(p + 4);
        }
        let mut tmp = [0u8; 8192];
        let n = s.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

async fn fill<S: AsyncRead + Unpin>(s: &mut S, buf: &mut Vec<u8>, want: usize) -> Option<()> {
    while buf.len() < want {
        let mut tmp = [0u8; 8192];
        let n = s.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Some(())
}

/// Read one request from `buf`/`s`; consumed bytes are drained from `buf`.
pub async fn read_request<S: AsyncRead + Unpin>(s: &mut S, buf: &mut Vec<u8>) -> Option<Req> {
    let head_len = read_head(s, buf).await?;
    let head = String::from_utf8_lossy(&buf[..head_len]).into_owned();
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut it = first.split(' ');
    let method = it.next()?.to_owned();
    let target = it.next()?.to_owned();
    let mut headers = Vec::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.to_owned()),
        None => (target.clone(), String::new()),
    };
    let mut req = Req {
        method,
        target,
        path,
        query,
        headers,
        ..Req::default()
    };
    buf.drain(..head_len);
    let chunked = req
        .header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    if chunked {
        let mut body = Vec::new();
        loop {
            // Chunk size line.
            let line_end = loop {
                if let Some(p) = buf.windows(2).position(|w| w == b"\r\n") {
                    break p;
                }
                fill(s, buf, buf.len() + 1).await?;
            };
            let size_line = String::from_utf8_lossy(&buf[..line_end]).into_owned();
            let size = usize::from_str_radix(size_line.split(';').next()?.trim(), 16).ok()?;
            buf.drain(..line_end + 2);
            if size == 0 {
                // Trailer ends with an empty line.
                fill(s, buf, 2).await?;
                buf.drain(..2);
                break;
            }
            fill(s, buf, size + 2).await?;
            body.extend_from_slice(&buf[..size]);
            buf.drain(..size + 2);
        }
        req.body = body;
    } else if let Some(n) = req
        .header("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        fill(s, buf, n).await?;
        req.body = buf.drain(..n).collect();
    }
    Some(req)
}

/// Write `resp` to `s`.
pub async fn write_response<S: AsyncWrite + Unpin>(
    s: &mut S,
    resp: &Resp,
    head_only: bool,
) -> bool {
    let mut out = format!("HTTP/1.1 {} {}\r\n", resp.status, reason(resp.status)).into_bytes();
    for (k, v) in &resp.headers {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n", resp.body.len()).as_bytes());
    if resp.close {
        out.extend_from_slice(b"Connection: close\r\n");
    }
    out.extend_from_slice(b"\r\n");
    if !head_only {
        out.extend_from_slice(&resp.body);
    }
    s.write_all(&out).await.is_ok() && s.flush().await.is_ok()
}

async fn serve_conn<S: AsyncRead + AsyncWrite + Unpin>(
    mut s: S,
    handler: Handler,
    log: Arc<Mutex<Vec<Req>>>,
    tls: bool,
    client_cert: bool,
) {
    let mut buf = Vec::new();
    while let Some(mut req) = read_request(&mut s, &mut buf).await {
        req.tls = tls;
        req.at = Some(std::time::Instant::now());
        req.client_cert = client_cert;
        log.lock().unwrap().push(req.clone());
        let mut resp = handler(&req);
        if req
            .header("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"))
        {
            resp.close = true;
        }
        if !resp.delay.is_zero() {
            tokio::time::sleep(resp.delay).await;
        }
        if !write_response(&mut s, &resp, req.method == "HEAD").await || resp.close {
            return;
        }
    }
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}
