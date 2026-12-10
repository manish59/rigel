//! HTTP/3 over QUIC (`quinn` + `h3`), behind the engine's normal send path.
//!
//! One [`H3Client`] is built per distinct network configuration (it lives in the same kind of
//! cache as the `reqwest::Client`, keyed the same way) and pools one QUIC connection per
//! origin. TLS comes from the same rustls config the HTTP/1-2 path uses (root store, custom
//! CAs, client certificate, `verify_tls`), with ALPN set to `h3`.
//!
//! Responses are handed back as a `reqwest::Response` so the caller's redirect, cookie,
//! size-cap, spool and progress code runs unchanged. Only `Content-Encoding: zstd` is decoded
//! here (the engine already links zstd); `Accept-Encoding` advertises nothing else.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes};
use futures_util::{Stream, StreamExt};
use h3::client::{RequestStream, SendRequest};
use rigel_model::NetworkSettings;
use rigel_script::Header;

use super::HostOverride;
use crate::multipart::Segment;

/// Why an HTTP/3 attempt failed.
#[derive(Debug)]
pub(crate) enum H3Error {
    /// No connection was made, so nothing was sent: `Auto` may still use TCP.
    Connect(String),
    /// The request itself is not valid (bad header, bad URL).
    Invalid(String),
    /// The connection worked but the exchange failed.
    Transport(String),
}

impl H3Error {
    /// The message shown to the user.
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Connect(m) | Self::Invalid(m) | Self::Transport(m) => m,
        }
    }
}

/// A request body for HTTP/3.
pub(crate) enum H3Body {
    None,
    Bytes(Bytes),
    /// Streamed from disk (files, multipart); the second value counts sent bytes.
    Stream(Vec<Segment>, Option<Arc<crate::spool::Progress>>),
}

type Opener = h3_quinn::OpenStreams;
type Bidi = h3_quinn::BidiStream<Bytes>;

struct Pooled {
    send: SendRequest<Opener, Bytes>,
    conn: quinn::Connection,
    last_used: Instant,
}

/// Pooled QUIC connections idle longer than this are closed.
const POOL_IDLE: Duration = Duration::from_secs(90);
/// Most pooled QUIC connections per client.
const POOL_MAX: usize = 64;
/// Largest response header block accepted (RFC 9114 `SETTINGS_MAX_FIELD_SECTION_SIZE`).
const MAX_FIELD_SECTION: u64 = 64 * 1024;

/// An HTTP/3 client for one network configuration.
pub(crate) struct H3Client {
    cfg: quinn::ClientConfig,
    endpoints: Mutex<[Option<quinn::Endpoint>; 2]>,
    pool: tokio::sync::Mutex<HashMap<(String, u16), Pooled>>,
    overrides: Option<HostOverride>,
    connect_timeout: Duration,
    user_agent: String,
    jar: Arc<dyn reqwest::cookie::CookieStore>,
}

impl H3Client {
    /// Build a client from the rustls config used for HTTP/1-2 (ALPN already `h3`).
    pub(crate) fn new(
        tls: rustls::ClientConfig,
        overrides: Option<HostOverride>,
        connect_timeout: Duration,
        user_agent: String,
        jar: Arc<dyn reqwest::cookie::CookieStore>,
    ) -> Result<Self, String> {
        let quic = quinn::crypto::rustls::QuicClientConfig::try_from(Arc::new(tls))
            .map_err(|e| format!("this TLS configuration cannot be used for HTTP/3: {e}"))?;
        let mut cfg = quinn::ClientConfig::new(Arc::new(quic));
        // No keep-alive: an idle connection ends by itself (and the pool evicts it).
        cfg.transport_config(Arc::new(quinn::TransportConfig::default()));
        Ok(Self {
            cfg,
            endpoints: Mutex::new([None, None]),
            pool: tokio::sync::Mutex::default(),
            overrides,
            connect_timeout,
            user_agent,
            jar,
        })
    }

    fn endpoint(&self, v4: bool) -> Result<quinn::Endpoint, String> {
        let mut eps = self.endpoints.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut eps[usize::from(!v4)];
        if let Some(e) = slot {
            return Ok(e.clone());
        }
        let bind: SocketAddr = if v4 {
            (std::net::Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let ep = quinn::Endpoint::client(bind)
            .map_err(|e| format!("cannot open a UDP socket for HTTP/3: {e}"))?;
        *slot = Some(ep.clone());
        Ok(ep)
    }

    /// Resolve `host`, honouring aliases and the request's address filters.
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        let rec = super::timing::CURRENT.try_with(Arc::clone).ok();
        let fixed = self.overrides.as_ref().and_then(|o| o(host));
        let mut addrs: Vec<SocketAddr> = match fixed {
            Some(ips) => ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect(),
            None => tokio::net::lookup_host((host, port))
                .await
                .map_err(|e| format!("cannot resolve {host}: {e}"))?
                .collect(),
        };
        if let Some(r) = &rec {
            let mut refused = None;
            addrs.retain(|a| match r.check_addr(host, a.ip()) {
                Ok(()) => true,
                Err(why) => {
                    refused.get_or_insert(why);
                    false
                }
            });
            if addrs.is_empty()
                && let Some(why) = refused
            {
                return Err(format!("refused by address policy: {why}"));
            }
        }
        if addrs.is_empty() {
            return Err(format!("{host} has no addresses"));
        }
        Ok(addrs)
    }

    /// Open a QUIC connection to `host:port`, taking at most `budget`.
    async fn connect(&self, host: &str, port: u16, budget: Duration) -> Result<Pooled, H3Error> {
        let started = Instant::now();
        let addrs = self.resolve(host, port).await.map_err(H3Error::Connect)?;
        let dns_end = Instant::now();
        let blocked = || {
            H3Error::Connect(format!(
                "no HTTP/3 answer from {host}:{port} within {} ms (UDP may be blocked, or the \
                 server does not speak HTTP/3)",
                budget.as_millis()
            ))
        };
        // Each address gets an equal share of what is left, so a dead IPv6 address cannot use
        // the whole budget before IPv4 is tried.
        let mut last: Option<H3Error> = None;
        let mut conn = None;
        let total = addrs.len();
        for (i, addr) in addrs.into_iter().enumerate() {
            let left = budget.saturating_sub(started.elapsed());
            let share = left / u32::try_from(total - i).unwrap_or(1);
            let ep = self.endpoint(addr.is_ipv4()).map_err(H3Error::Connect)?;
            let connecting = ep
                .connect_with(self.cfg.clone(), addr, host)
                .map_err(|e| H3Error::Connect(format!("cannot start HTTP/3 to {host}: {e}")))?;
            match tokio::time::timeout(share, connecting).await {
                Ok(Ok(c)) => {
                    conn = Some(c);
                    break;
                }
                Ok(Err(e)) => last = Some(connect_error(host, port, &e, &blocked)),
                Err(_) => last = Some(blocked()),
            }
        }
        let Some(conn) = conn else {
            return Err(last.unwrap_or_else(blocked));
        };
        let (mut driver, send) = h3::client::builder()
            .max_field_section_size(MAX_FIELD_SECTION)
            .build(h3_quinn::Connection::new(conn.clone()))
            .await
            .map_err(|e| {
                H3Error::Connect(format!("HTTP/3 setup with {host}:{port} failed: {e}"))
            })?;
        tokio::spawn(async move {
            let _ = driver.wait_idle().await;
        });
        if let Ok(rec) = super::timing::CURRENT.try_with(Arc::clone) {
            rec.record_quic(started, dns_end, Instant::now());
        }
        Ok(Pooled {
            send,
            conn,
            last_used: Instant::now(),
        })
    }

    /// A pooled connection to the origin, or a new one.
    async fn session(
        &self,
        host: &str,
        port: u16,
        budget: Duration,
        fresh: bool,
    ) -> Result<Pooled, H3Error> {
        let key = (host.to_ascii_lowercase(), port);
        if !fresh {
            let mut pool = self.pool.lock().await;
            match pool.get_mut(&key) {
                Some(p) if p.conn.close_reason().is_none() => {
                    p.last_used = Instant::now();
                    return Ok(Pooled {
                        send: p.send.clone(),
                        conn: p.conn.clone(),
                        last_used: p.last_used,
                    });
                }
                Some(_) => {
                    pool.remove(&key);
                }
                None => {}
            }
        }
        let made = self.connect(host, port, budget).await?;
        let mut pool = self.pool.lock().await;
        let now = Instant::now();
        pool.retain(|_, p| {
            let keep =
                p.conn.close_reason().is_none() && now.duration_since(p.last_used) < POOL_IDLE;
            if !keep {
                p.conn.close(0u32.into(), b"idle");
            }
            keep
        });
        if pool.len() >= POOL_MAX
            && let Some(oldest) = pool
                .iter()
                .min_by_key(|(_, p)| p.last_used)
                .map(|(k, _)| k.clone())
            && let Some(p) = pool.remove(&oldest)
        {
            p.conn.close(0u32.into(), b"pool full");
        }
        pool.insert(
            key,
            Pooled {
                send: made.send.clone(),
                conn: made.conn.clone(),
                last_used: made.last_used,
            },
        );
        Ok(made)
    }

    /// Send one request over HTTP/3 to `connect_port` of the URL's host and return the
    /// response with a streaming body.
    pub(crate) async fn send(
        &self,
        method: &reqwest::Method,
        url: &url::Url,
        headers: &[Header],
        body: H3Body,
        connect_port: u16,
        handshake_budget: Duration,
    ) -> Result<reqwest::Response, H3Error> {
        let host = url
            .host_str()
            .ok_or_else(|| H3Error::Invalid("the URL has no host".into()))?
            .trim_matches(['[', ']'])
            .to_owned();
        let head = self.request_head(method, url, headers)?;
        let budget = handshake_budget.min(self.connect_timeout);
        let mut fresh = false;
        let mut stream = loop {
            let mut session = self.session(&host, connect_port, budget, fresh).await?;
            match session.send.send_request(head.clone()).await {
                Ok(s) => break s,
                // A pooled connection can have died since it was last used.
                Err(_) if !fresh => {
                    fresh = true;
                    self.pool
                        .lock()
                        .await
                        .remove(&(host.to_ascii_lowercase(), connect_port));
                }
                Err(e) => return Err(H3Error::Transport(format!("HTTP/3 request failed: {e}"))),
            }
        };
        let fail = |what: &str, e: &dyn std::fmt::Display| {
            H3Error::Transport(format!("HTTP/3 {what} failed: {e}"))
        };
        match body {
            H3Body::None => {}
            H3Body::Bytes(b) => {
                if !b.is_empty() {
                    stream.send_data(b).await.map_err(|e| fail("upload", &e))?;
                }
            }
            H3Body::Stream(segs, progress) => {
                let mut chunks = std::pin::pin!(crate::multipart::stream(segs));
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk
                        .map_err(|e| H3Error::Invalid(format!("cannot read the upload: {e}")))?;
                    if let Some(p) = &progress {
                        p.add_sent(chunk.len() as u64);
                    }
                    stream
                        .send_data(chunk)
                        .await
                        .map_err(|e| fail("upload", &e))?;
                }
            }
        }
        stream.finish().await.map_err(|e| fail("upload", &e))?;
        let resp = stream
            .recv_response()
            .await
            .map_err(|e| fail("response", &e))?;
        let (mut parts, ()) = resp.into_parts();
        self.store_cookies(url, &parts.headers);
        parts.version = http::Version::HTTP_3;
        let raw = chunk_stream(stream);
        let body = if is_zstd(&parts.headers) {
            parts.headers.remove(http::header::CONTENT_ENCODING);
            parts.headers.remove(http::header::CONTENT_LENGTH);
            reqwest::Body::wrap_stream(zstd_decode(raw))
        } else {
            reqwest::Body::wrap_stream(raw)
        };
        Ok(reqwest::Response::from(http::Response::from_parts(
            parts, body,
        )))
    }

    fn store_cookies(&self, url: &url::Url, headers: &http::HeaderMap) {
        let mut set = headers.get_all(http::header::SET_COOKIE).iter().peekable();
        if set.peek().is_some() {
            self.jar.set_cookies(&mut set, url);
        }
    }

    fn request_head(
        &self,
        method: &reqwest::Method,
        url: &url::Url,
        headers: &[Header],
    ) -> Result<http::Request<()>, H3Error> {
        let mut req = http::Request::builder()
            .method(method.clone())
            .uri(url.as_str());
        let map = req
            .headers_mut()
            .ok_or_else(|| H3Error::Invalid("invalid request".into()))?;
        for h in headers {
            if h.key.eq_ignore_ascii_case("accept-encoding") {
                continue;
            }
            // Connection-specific headers do not exist in HTTP/3; `Host` is `:authority`.
            if [
                "host",
                "connection",
                "keep-alive",
                "proxy-connection",
                "transfer-encoding",
                "upgrade",
            ]
            .iter()
            .any(|n| h.key.eq_ignore_ascii_case(n))
            {
                continue;
            }
            let name = http::HeaderName::from_bytes(h.key.as_bytes())
                .map_err(|_| H3Error::Invalid(format!("invalid header name {:?}", h.key)))?;
            let value = http::HeaderValue::from_bytes(h.value.as_bytes())
                .map_err(|_| H3Error::Invalid(format!("invalid value for header {}", h.key)))?;
            map.append(name, value);
        }
        let mut default = |name: http::HeaderName, value: &str| {
            if !map.contains_key(&name)
                && let Ok(v) = http::HeaderValue::from_str(value)
            {
                map.insert(name, v);
            }
        };
        default(http::header::USER_AGENT, &self.user_agent);
        default(http::header::ACCEPT, "*/*");
        // Only codecs this path can decode: a user-set list is cut down to those.
        let wanted = headers
            .iter()
            .filter(|h| h.key.eq_ignore_ascii_case("accept-encoding"))
            .map(|h| h.value.as_str())
            .collect::<Vec<_>>();
        let encodings = if wanted.is_empty() {
            Some("zstd".to_owned())
        } else {
            decodable_encodings(&wanted.join(","))
        };
        if let Some(v) = encodings.and_then(|v| http::HeaderValue::from_str(&v).ok()) {
            map.insert(http::header::ACCEPT_ENCODING, v);
        }
        if !map.contains_key(http::header::COOKIE)
            && let Some(c) = self.jar.cookies(url)
        {
            map.insert(http::header::COOKIE, c);
        }
        req.body(())
            .map_err(|e| H3Error::Invalid(format!("invalid request: {e}")))
    }
}

/// A clear message for a failed QUIC handshake.
fn connect_error(
    host: &str,
    port: u16,
    e: &quinn::ConnectionError,
    blocked: &dyn Fn() -> H3Error,
) -> H3Error {
    use quinn::ConnectionError as C;
    match e {
        C::TimedOut => blocked(),
        C::TransportError(t) if t.code == quinn::TransportErrorCode::crypto(120) => {
            H3Error::Connect(format!(
                "{host}:{port} does not speak HTTP/3 (it refused the h3 protocol during the handshake)"
            ))
        }
        other => H3Error::Connect(format!(
            "HTTP/3 connection to {host}:{port} failed: {other}"
        )),
    }
}

/// `gzip, br;q=0.8, zstd, identity` cut down to the codings HTTP/3 can decode (`zstd`,
/// `identity`); `None` when nothing is left.
pub(crate) fn decodable_encodings(list: &str) -> Option<String> {
    let kept: Vec<&str> = list
        .split(',')
        .map(str::trim)
        .filter(|e| {
            let name = e.split(';').next().unwrap_or("").trim();
            name.eq_ignore_ascii_case("zstd") || name.eq_ignore_ascii_case("identity")
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join(", "))
}

fn is_zstd(h: &http::HeaderMap) -> bool {
    h.get(http::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("zstd"))
}

/// The response body as a stream of chunks.
fn chunk_stream(
    stream: RequestStream<Bidi, Bytes>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    futures_util::stream::try_unfold(stream, |mut s| async move {
        match s.recv_data().await {
            Ok(Some(mut b)) => {
                let n = b.remaining();
                Ok(Some((b.copy_to_bytes(n), s)))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(std::io::Error::other(format!(
                "HTTP/3 download failed: {e}"
            ))),
        }
    })
}

/// Decode a zstd stream in bounded steps (a small input cannot expand into one huge chunk).
fn zstd_decode(
    inner: impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    use zstd::stream::raw::{Decoder, Operation};
    struct St<S> {
        inner: std::pin::Pin<Box<S>>,
        dec: Decoder<'static>,
        pending: Bytes,
        /// Inside a frame (it has not reported completion yet).
        in_frame: bool,
    }
    let state = Decoder::new().map(|dec| St {
        inner: Box::pin(inner),
        dec,
        pending: Bytes::new(),
        in_frame: false,
    });
    futures_util::stream::try_unfold(state, |state| async move {
        let mut st = state?;
        loop {
            if st.pending.is_empty() {
                match st.inner.next().await {
                    Some(Ok(b)) => st.pending = b,
                    Some(Err(e)) => return Err(e),
                    None if st.in_frame => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "the zstd body ended before its last frame was complete",
                        ));
                    }
                    None => return Ok(None),
                }
                continue;
            }
            let mut out = vec![0u8; 64 * 1024];
            let s = st.dec.run_on_buffers(&st.pending, &mut out)?;
            st.pending.advance(s.bytes_read);
            st.in_frame = s.remaining != 0;
            if s.bytes_written > 0 {
                out.truncate(s.bytes_written);
                return Ok(Some((Bytes::from(out), Ok::<_, std::io::Error>(st))));
            }
            if s.bytes_read == 0 {
                // No progress: drop the rest rather than spin.
                st.pending = Bytes::new();
            }
        }
    })
}

/// The HTTP/3 settings of a network configuration: the same TLS, ALPN `h3`.
pub(crate) fn h3_net(net: &NetworkSettings) -> NetworkSettings {
    let mut n = net.clone();
    n.http_version = rigel_model::HttpVersion::Http3;
    n
}

/// Longest an `Alt-Svc` advertisement is remembered (30 days).
const MAX_ALT_SVC_AGE_SECS: u64 = 30 * 86_400;

/// One `Alt-Svc` advertisement for the origin's own host.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AltSvc {
    /// `Alt-Svc: clear`.
    Clear,
    /// h3 is available on this UDP port for this long.
    H3 { port: u16, max_age: Duration },
}

/// What an `Alt-Svc` header says about HTTP/3 for `host` (same host only; `None` when it says
/// nothing about h3).
pub(crate) fn parse_alt_svc(value: &str, host: &str) -> Option<AltSvc> {
    if value.trim().eq_ignore_ascii_case("clear") {
        return Some(AltSvc::Clear);
    }
    for entry in value.split(',') {
        let mut parts = entry.split(';');
        let Some((proto, authority)) = parts.next().and_then(|p| p.trim().split_once('=')) else {
            continue;
        };
        if proto.trim() != "h3" {
            continue;
        }
        let authority = authority.trim().trim_matches('"');
        let Some((alt_host, port)) = authority.rsplit_once(':') else {
            continue;
        };
        let alt_host = alt_host.trim_matches(['[', ']']);
        if !alt_host.is_empty() && !alt_host.eq_ignore_ascii_case(host) {
            continue;
        }
        let Ok(port) = port.parse::<u16>() else {
            continue;
        };
        let max_age = parts
            .filter_map(|p| p.trim().strip_prefix("ma="))
            .find_map(|s| s.trim().trim_matches('"').parse::<u64>().ok())
            .unwrap_or(86_400)
            .min(MAX_ALT_SVC_AGE_SECS);
        return Some(AltSvc::H3 {
            port,
            max_age: Duration::from_secs(max_age),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_encoding_keeps_only_decodable_codings() {
        assert_eq!(decodable_encodings("gzip, deflate, br"), None);
        assert_eq!(
            decodable_encodings("gzip, zstd;q=0.5, br, identity").as_deref(),
            Some("zstd;q=0.5, identity")
        );
    }

    #[test]
    fn alt_svc_parsing() {
        let h3 = |port, secs| {
            Some(AltSvc::H3 {
                port,
                max_age: Duration::from_secs(secs),
            })
        };
        assert_eq!(
            parse_alt_svc("h3=\":443\"; ma=3600", "x.test"),
            h3(443, 3600)
        );
        assert_eq!(
            parse_alt_svc("h3-29=\":443\", h3=\":8443\"", "x.test"),
            h3(8443, 86_400)
        );
        assert_eq!(parse_alt_svc("clear", "x.test"), Some(AltSvc::Clear));
        // An absurd max-age is clamped to 30 days (and cannot overflow a clock later).
        assert_eq!(
            parse_alt_svc("h3=\":443\"; ma=18446744073709551615", "x.test"),
            h3(443, 30 * 86_400)
        );
        assert_eq!(parse_alt_svc("h2=\":443\"", "x.test"), None);
        // Another host is not the same origin: ignored.
        assert_eq!(parse_alt_svc("h3=\"cdn.test:443\"", "x.test"), None);
        assert_eq!(
            parse_alt_svc("h3=\"X.test:443\"", "x.test"),
            h3(443, 86_400)
        );
    }
}
