//! A tiny forward proxy: forwards plain HTTP requests, tunnels `CONNECT`, and
//! records everything that passed through it.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::Serve;
use crate::http::{Req, Resp, read_request, write_response};

/// A running proxy.
pub struct Proxy {
    server: Serve,
    log: Arc<Mutex<Vec<Req>>>,
}

impl Proxy {
    /// Start a proxy. With `credentials` (`user:pass`), requests without a
    /// matching `Proxy-Authorization: Basic` get `407`.
    pub fn start(credentials: Option<&str>) -> Self {
        let log: Arc<Mutex<Vec<Req>>> = Arc::default();
        let l2 = log.clone();
        let want = credentials.map(|c| {
            format!(
                "Basic {}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, c)
            )
        });
        let server = crate::spawn_accept(move |sock| {
            let log = l2.clone();
            let want = want.clone();
            async move { handle(sock, log, want).await }
        });
        Self { server, log }
    }
    /// `http://127.0.0.1:port`, for use as a proxy URL.
    pub fn url(&self) -> String {
        format!("http://{}", self.server.addr)
    }
    /// Every request seen by the proxy (CONNECT requests included).
    pub fn requests(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }
}

async fn handle(mut c: TcpStream, log: Arc<Mutex<Vec<Req>>>, want: Option<String>) {
    let mut buf = Vec::new();
    let Some(req) = read_request(&mut c, &mut buf).await else {
        return;
    };
    log.lock().unwrap().push(req.clone());
    if let Some(w) = &want
        && req.header("proxy-authorization") != Some(w.as_str())
    {
        let r = Resp::status(407).header("Proxy-Authenticate", "Basic realm=\"proxy\"");
        let _ = write_response(&mut c, &r, false).await;
        return;
    }
    if req.method == "CONNECT" {
        let Ok(mut up) = TcpStream::connect(&req.target).await else {
            let _ = write_response(&mut c, &Resp::status(502), false).await;
            return;
        };
        let _ = c
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await;
        if !buf.is_empty() {
            let _ = up.write_all(&buf).await;
        }
        let _ = tokio::io::copy_bidirectional(&mut c, &mut up).await;
        return;
    }
    let Ok(u) = url::Url::parse(&req.target) else {
        let _ = write_response(&mut c, &Resp::status(400), false).await;
        return;
    };
    let host = u.host_str().unwrap_or("127.0.0.1").to_owned();
    let port = u.port_or_known_default().unwrap_or(80);
    let Ok(mut up) = TcpStream::connect((host.as_str(), port)).await else {
        let _ = write_response(&mut c, &Resp::status(502), false).await;
        return;
    };
    let mut path = u.path().to_owned();
    if let Some(q) = u.query() {
        path.push('?');
        path.push_str(q);
    }
    let mut out = format!("{} {path} HTTP/1.1\r\n", req.method).into_bytes();
    for (k, v) in &req.headers {
        let l = k.to_ascii_lowercase();
        if l.starts_with("proxy-") || l == "connection" {
            continue;
        }
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"X-Forwarded-By: rigel-testkit-proxy\r\nConnection: close\r\n\r\n");
    out.extend_from_slice(&req.body);
    if up.write_all(&out).await.is_err() {
        return;
    }
    let mut resp = Vec::new();
    let _ = up.read_to_end(&mut resp).await;
    let _ = c.write_all(&resp).await;
}
