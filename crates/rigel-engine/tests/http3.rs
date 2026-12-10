//! HTTP/3 against an in-process quinn + h3 server on 127.0.0.1 with a throw-away CA (no
//! network): GET/POST, headers, large streamed bodies, forced-h3 failure, `Alt-Svc` upgrade,
//! cookies, redirects, timeouts, cancellation, host aliases and proxies.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::{Buf, Bytes};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType,
};
use rigel_engine::http::HttpError;
use rigel_engine::net::AddressFilter;
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest};
use rigel_model::hosts::HostAliases;
use rigel_model::{
    HttpVersion, NetworkSettings, ProxyMode, ProxySettings, RequestSettings, TlsSettings,
};
use rigel_script::Header;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

// ---------------------------------------------------------------------------
// PKI
// ---------------------------------------------------------------------------

struct Pki {
    ca_pem: String,
    leaf_der: CertificateDer<'static>,
    key_der: Vec<u8>,
}

fn make_pki() -> Pki {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(DnType::CommonName, "Rigel Test CA");
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca, ca_key);

    let key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(Vec::<String>::new()).unwrap();
    leaf.distinguished_name
        .push(DnType::CommonName, "h3 test server");
    leaf.subject_alt_names = vec![
        SanType::DnsName("shop.test".try_into().unwrap()),
        SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    ];
    let cert = leaf.signed_by(&key, &issuer).unwrap();
    Pki {
        ca_pem: ca_cert.pem(),
        leaf_der: cert.der().clone(),
        key_der: key.serialize_der(),
    }
}

fn server_tls(pki: &Pki, alpn: &[&[u8]]) -> rustls::ServerConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![pki.leaf_der.clone()],
            PrivateKeyDer::from(PrivatePkcs8KeyDer::from(pki.key_der.clone())),
        )
        .unwrap();
    cfg.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
    cfg
}

// ---------------------------------------------------------------------------
// The h3 server
// ---------------------------------------------------------------------------

type Seen = Arc<Mutex<Vec<(String, String, http::HeaderMap)>>>;

struct H3Server {
    port: u16,
    seen: Seen,
    _endpoint: quinn::Endpoint,
}

const BIG: usize = 8 * 1024 * 1024;

async fn h3_server(pki: &Pki) -> H3Server {
    let quic =
        quinn::crypto::rustls::QuicServerConfig::try_from(server_tls(pki, &[b"h3"])).unwrap();
    let cfg = quinn::ServerConfig::with_crypto(Arc::new(quic));
    let endpoint = quinn::Endpoint::server(cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
    let port = endpoint.local_addr().unwrap().port();
    let seen: Seen = Arc::default();
    let ep = endpoint.clone();
    let log = seen.clone();
    tokio::spawn(async move {
        while let Some(incoming) = ep.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let Ok(conn) = incoming.await else { return };
                let Ok(mut h3c) =
                    h3::server::Connection::new(h3_quinn::Connection::new(conn)).await
                else {
                    return;
                };
                while let Ok(Some(resolver)) = h3c.accept().await {
                    let log = log.clone();
                    tokio::spawn(async move {
                        let _ = handle(resolver, log).await;
                    });
                }
            });
        }
    });
    H3Server {
        port,
        seen,
        _endpoint: endpoint,
    }
}

type Resolver = h3::server::RequestResolver<h3_quinn::Connection, Bytes>;

async fn handle(resolver: Resolver, log: Seen) -> Result<(), Box<dyn std::error::Error>> {
    let (req, mut stream) = resolver.resolve_request().await?;
    let mut body = Vec::new();
    while let Some(mut b) = stream.recv_data().await? {
        let n = b.remaining();
        body.extend_from_slice(&b.copy_to_bytes(n));
    }
    log.lock().unwrap().push((
        req.method().to_string(),
        req.uri().to_string(),
        req.headers().clone(),
    ));
    let path = req.uri().path().to_owned();
    let respond = |status: u16| {
        http::Response::builder()
            .status(status)
            .header("x-served-by", "rigel-h3-test")
    };
    match path.as_str() {
        "/hello" => {
            let r = respond(200)
                .header("set-cookie", "sid=abc; Path=/")
                .body(())?;
            stream.send_response(r).await?;
            stream.send_data(Bytes::from("hello over h3")).await?;
        }
        "/echo" => {
            let ct = req
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-");
            let text = format!(
                "method={} len={} ct={ct} body={}",
                req.method(),
                body.len(),
                String::from_utf8_lossy(&body[..body.len().min(64)])
            );
            stream.send_response(respond(200).body(())?).await?;
            stream.send_data(Bytes::from(text)).await?;
        }
        "/cookie" => {
            let c = req
                .headers()
                .get("cookie")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("none")
                .to_owned();
            stream.send_response(respond(200).body(())?).await?;
            stream.send_data(Bytes::from(c)).await?;
        }
        "/redirect" => {
            let r = respond(302).header("location", "/hello").body(())?;
            stream.send_response(r).await?;
        }
        "/big" => {
            stream.send_response(respond(200).body(())?).await?;
            let chunk = Bytes::from(vec![b'x'; 64 * 1024]);
            for _ in 0..BIG / chunk.len() {
                stream.send_data(chunk.clone()).await?;
            }
        }
        "/slow" => {
            tokio::time::sleep(Duration::from_secs(10)).await;
            stream.send_response(respond(200).body(())?).await?;
        }
        "/ae" => {
            let ae = req
                .headers()
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("absent")
                .to_owned();
            stream.send_response(respond(200).body(())?).await?;
            stream.send_data(Bytes::from(ae)).await?;
        }
        "/zstd-cut" => {
            let packed = zstd::bulk::compress(b"cut short ".repeat(5000).as_slice(), 3)?;
            let r = respond(200).header("content-encoding", "zstd").body(())?;
            stream.send_response(r).await?;
            stream
                .send_data(Bytes::from(packed[..packed.len() / 2].to_vec()))
                .await?;
        }
        "/zstd" => {
            let packed = zstd::bulk::compress(b"zstd over h3 ".repeat(1000).as_slice(), 3)?;
            let r = respond(200).header("content-encoding", "zstd").body(())?;
            stream.send_response(r).await?;
            stream.send_data(Bytes::from(packed)).await?;
        }
        _ => {
            stream.send_response(respond(404).body(())?).await?;
        }
    }
    stream.finish().await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Client helpers
// ---------------------------------------------------------------------------

fn net(ca_path: &str, version: HttpVersion) -> NetworkSettings {
    NetworkSettings {
        tls: TlsSettings {
            ca_bundles: vec![ca_path.to_owned()],
            replace_system_roots: true,
            ..TlsSettings::default()
        },
        http_version: version,
        proxy: ProxySettings {
            mode: ProxyMode::None,
            ..ProxySettings::default()
        },
    }
}

fn settings(n: NetworkSettings) -> RequestSettings {
    RequestSettings {
        timeout_ms: Some(10_000),
        network: Some(n),
        ..RequestSettings::default()
    }
}

fn req(method: &str, url: &str, headers: &[(&str, &str)], body: PreparedBody) -> PreparedRequest {
    PreparedRequest {
        method: method.into(),
        url: url.into(),
        headers: headers
            .iter()
            .map(|(k, v)| Header {
                key: (*k).into(),
                value: (*v).into(),
            })
            .collect(),
        body,
    }
}

fn text(r: &rigel_engine::HttpResponse) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

struct Env {
    _dir: tempfile::TempDir,
    ca: String,
    pki: Pki,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki();
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, &pki.ca_pem).unwrap();
    Env {
        ca: ca.to_string_lossy().into_owned(),
        _dir: dir,
        pki,
    }
}

fn forced(env: &Env) -> RequestSettings {
    settings(net(&env.ca, HttpVersion::Http3))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_over_h3_shows_the_protocol_headers_and_timing() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let url = format!("https://127.0.0.1:{}/hello", srv.port);
    let r = http
        .send(
            &req("GET", &url, &[("x-custom", "42")], PreparedBody::None),
            &forced(&env),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.http_version, "HTTP/3");
    assert_eq!(text(&r), "hello over h3");
    assert_eq!(r.header("x-served-by"), Some("rigel-h3-test"));
    assert!(!r.timing.connection_reused);
    assert!(r.timing.connect_ms > 0.0, "QUIC handshake time is reported");
    assert_eq!(
        r.timing.tls_ms, 0.0,
        "QUIC reports connect and TLS together"
    );

    // The server saw our headers (and the defaults a browser-like client adds).
    {
        let seen = srv.seen.lock().unwrap();
        let (_, _, h) = &seen[0];
        assert_eq!(h["x-custom"], "42");
        assert!(h["user-agent"].to_str().unwrap().starts_with("Rigel/"));
    }

    // The second request reuses the QUIC connection.
    let r2 = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap();
    assert!(r2.timing.connection_reused);
}

#[tokio::test]
async fn post_with_a_body_over_h3() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let url = format!("https://127.0.0.1:{}/echo", srv.port);
    let r = http
        .send(
            &req(
                "POST",
                &url,
                &[("content-type", "application/json")],
                PreparedBody::Bytes(Bytes::from_static(b"{\"a\":1}")),
            ),
            &forced(&env),
        )
        .await
        .unwrap();
    assert_eq!(
        text(&r),
        "method=POST len=7 ct=application/json body={\"a\":1}"
    );
}

#[tokio::test]
async fn a_large_file_upload_streams_over_h3() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let path = env._dir.path().join("big.bin");
    std::fs::write(&path, vec![7u8; 3 * 1024 * 1024]).unwrap();
    let url = format!("https://127.0.0.1:{}/echo", srv.port);
    let r = http
        .send(
            &req(
                "PUT",
                &url,
                &[],
                PreparedBody::File {
                    path,
                    len: 3 * 1024 * 1024,
                },
            ),
            &forced(&env),
        )
        .await
        .unwrap();
    assert!(
        text(&r).starts_with("method=PUT len=3145728"),
        "{}",
        text(&r)
    );
}

#[tokio::test]
async fn a_large_response_streams_and_the_size_cap_applies() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let url = format!("https://127.0.0.1:{}/big", srv.port);
    let r = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap();
    assert_eq!(r.size(), BIG as u64);
    assert!(r.body.iter().all(|b| *b == b'x'));

    http.set_max_response_bytes(1024 * 1024);
    let err = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds"), "{err}");
}

#[tokio::test]
async fn zstd_encoded_responses_are_decoded() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let url = format!("https://127.0.0.1:{}/zstd", srv.port);
    let r = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap();
    assert_eq!(text(&r), "zstd over h3 ".repeat(1000));
    assert!(r.header("content-encoding").is_none());
}

#[tokio::test]
async fn forced_h3_fails_clearly_when_nothing_listens_on_udp() {
    let env = env();
    let port = {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.local_addr().unwrap().port()
    };
    let http = HttpClient::default();
    http.set_connect_timeout(Duration::from_millis(600));
    let url = format!("https://127.0.0.1:{port}/hello");
    let err = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("HTTP/3"), "{msg}");
    assert!(msg.contains("UDP"), "{msg}");
}

#[tokio::test]
async fn forced_h3_refuses_plain_http_and_proxies() {
    let env = env();
    let http = HttpClient::default();
    let err = http
        .send(
            &req("GET", "http://127.0.0.1:1/", &[], PreparedBody::None),
            &forced(&env),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("https"), "{err}");

    let mut n = net(&env.ca, HttpVersion::Http3);
    n.proxy = ProxySettings {
        mode: ProxyMode::Custom,
        url: "http://127.0.0.1:9".into(),
        ..ProxySettings::default()
    };
    let err = http
        .send(
            &req("GET", "https://127.0.0.1:1/", &[], PreparedBody::None),
            &settings(n.clone()),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("proxy"), "{err}");

    // A host on the bypass list does not use the proxy, so HTTP/3 proceeds.
    let srv = h3_server(&env.pki).await;
    n.proxy.no_proxy = "127.0.0.1".into();
    let r = http
        .send(
            &req(
                "GET",
                &format!("https://127.0.0.1:{}/hello", srv.port),
                &[],
                PreparedBody::None,
            ),
            &settings(n),
        )
        .await
        .unwrap();
    assert_eq!(r.http_version, "HTTP/3");
}

#[tokio::test]
async fn cookies_are_stored_and_sent_over_h3() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let base = format!("https://127.0.0.1:{}", srv.port);
    http.send(
        &req("GET", &format!("{base}/hello"), &[], PreparedBody::None),
        &forced(&env),
    )
    .await
    .unwrap();
    let r = http
        .send(
            &req("GET", &format!("{base}/cookie"), &[], PreparedBody::None),
            &forced(&env),
        )
        .await
        .unwrap();
    assert_eq!(text(&r), "sid=abc");
}

#[tokio::test]
async fn redirects_are_followed_over_h3() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let url = format!("https://127.0.0.1:{}/redirect", srv.port);
    let r = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert!(r.final_url.ends_with("/hello"), "{}", r.final_url);
    assert_eq!(r.http_version, "HTTP/3");

    let mut s = forced(&env);
    s.follow_redirects = false;
    let r = http
        .send(&req("GET", &url, &[], PreparedBody::None), &s)
        .await
        .unwrap();
    assert_eq!(r.status, 302);
}

#[tokio::test]
async fn timeouts_and_cancellation_leave_the_connection_usable() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let base = format!("https://127.0.0.1:{}", srv.port);
    let mut s = forced(&env);
    s.timeout_ms = Some(300);
    let err = http
        .send(
            &req("GET", &format!("{base}/slow"), &[], PreparedBody::None),
            &s,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, HttpError::Timeout(300)), "{err}");

    // Cancelling a send (as the app's Cancel does) drops the future.
    let h = http.clone();
    let st = forced(&env);
    let url = format!("{base}/slow");
    let task = tokio::spawn(async move {
        let _ = h
            .send(&req("GET", &url, &[], PreparedBody::None), &st)
            .await;
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    task.abort();
    let _ = task.await;

    let r = http
        .send(
            &req("GET", &format!("{base}/hello"), &[], PreparedBody::None),
            &forced(&env),
        )
        .await
        .unwrap();
    assert_eq!(text(&r), "hello over h3");
}

#[tokio::test]
async fn host_aliases_apply_to_h3() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    // `shop.test` has no DNS: only the alias can answer.
    http.set_host_aliases(HostAliases::new(
        &[("shop.test".to_owned(), "127.0.0.1".parse().unwrap())].into(),
    ));
    let url = format!("https://shop.test:{}/hello", srv.port);
    let r = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap();
    assert_eq!(text(&r), "hello over h3");
    let seen = srv.seen.lock().unwrap();
    assert_eq!(
        seen[0].1,
        format!("https://shop.test:{}/hello", srv.port),
        "the URL keeps the aliased name (it is the :authority and TLS server name)"
    );
}

/// An HTTPS-over-TCP server that advertises HTTP/3 on `udp_port` and answers HTTP/1.1.
async fn tcp_with_alt_svc(pki: &Pki, udp_port: u16) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = TlsAcceptor::from(Arc::new(server_tls(pki, &[b"http/1.1"])));
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = vec![0u8; 4096];
                loop {
                    match tls.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    let body = "hello over tcp";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nAlt-Svc: h3=\":{udp_port}\"; ma=60\r\n\
                         Content-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    if tls.write_all(resp.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

fn auto(env: &Env) -> RequestSettings {
    settings(net(&env.ca, HttpVersion::Auto))
}

#[tokio::test]
async fn auto_upgrades_to_h3_after_alt_svc() {
    let env = env();
    let h3 = h3_server(&env.pki).await;
    let tcp = tcp_with_alt_svc(&env.pki, h3.port).await;
    let http = HttpClient::default();
    let url = format!("https://127.0.0.1:{tcp}/hello");

    let first = http
        .send(&req("GET", &url, &[], PreparedBody::None), &auto(&env))
        .await
        .unwrap();
    assert_eq!(first.http_version, "HTTP/1.1");
    assert_eq!(text(&first), "hello over tcp");
    assert!(h3.seen.lock().unwrap().is_empty());

    let second = http
        .send(&req("GET", &url, &[], PreparedBody::None), &auto(&env))
        .await
        .unwrap();
    assert_eq!(second.http_version, "HTTP/3");
    assert_eq!(text(&second), "hello over h3");

    // A client of its own (fresh memory) has no advertisement yet: back to TCP.
    let other = HttpClient::default();
    let r = other
        .send(&req("GET", &url, &[], PreparedBody::None), &auto(&env))
        .await
        .unwrap();
    assert_eq!(r.http_version, "HTTP/1.1");

    // An explicit HTTP/1.1 choice never upgrades.
    let r = http
        .send(
            &req("GET", &url, &[], PreparedBody::None),
            &settings(net(&env.ca, HttpVersion::Http1)),
        )
        .await
        .unwrap();
    assert_eq!(r.http_version, "HTTP/1.1");
}

#[tokio::test]
async fn auto_falls_back_to_tcp_when_the_advertised_h3_is_unreachable() {
    let env = env();
    let dead_udp = {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.local_addr().unwrap().port()
    };
    let tcp = tcp_with_alt_svc(&env.pki, dead_udp).await;
    let http = HttpClient::default();
    http.set_connect_timeout(Duration::from_millis(500));
    let url = format!("https://127.0.0.1:{tcp}/hello");
    for _ in 0..3 {
        let r = http
            .send(&req("GET", &url, &[], PreparedBody::None), &auto(&env))
            .await
            .unwrap();
        assert_eq!(r.http_version, "HTTP/1.1");
        assert_eq!(text(&r), "hello over tcp");
    }
}

#[tokio::test]
async fn accept_encoding_is_cut_down_to_what_h3_can_decode() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let url = format!("https://127.0.0.1:{}/ae", srv.port);
    let ask = |v: &'static str| {
        let (http, env, url) = (http.clone(), &env, url.clone());
        async move {
            let r = http
                .send(
                    &req("GET", &url, &[("Accept-Encoding", v)], PreparedBody::None),
                    &forced(env),
                )
                .await
                .unwrap();
            text(&r)
        }
    };
    // A Postman-style header: nothing decodable is left, so the header is dropped.
    assert_eq!(ask("gzip, deflate, br").await, "absent");
    assert_eq!(ask("gzip, zstd, br").await, "zstd");
    // No header at all: zstd is advertised.
    let r = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap();
    assert_eq!(text(&r), "zstd");
}

#[tokio::test]
async fn a_truncated_zstd_body_is_an_error_not_a_short_body() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let http = HttpClient::default();
    let url = format!("https://127.0.0.1:{}/zstd-cut", srv.port);
    let err = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap_err();
    assert!(err.to_string().to_lowercase().contains("zstd"), "{err}");
}

/// Allows connections while `open`, refuses them after.
#[derive(Debug)]
struct Gate(AtomicBool);

impl AddressFilter for Gate {
    fn check(&self, host: &str, _ip: IpAddr) -> Result<(), String> {
        if self.0.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(format!("{host} is not allowed in this test"))
        }
    }
}

fn aliased(http: &HttpClient) {
    http.set_host_aliases(HostAliases::new(
        &[("shop.test".to_owned(), "127.0.0.1".parse().unwrap())].into(),
    ));
}

#[tokio::test]
async fn the_address_filter_applies_to_forced_h3() {
    let env = env();
    let srv = h3_server(&env.pki).await;
    let gate = Arc::new(Gate(AtomicBool::new(false)));
    let http = HttpClient::default().with_address_filter(gate.clone());
    aliased(&http);
    // By name (checked where the name is resolved) and by literal address.
    for host in ["shop.test", "127.0.0.1"] {
        let url = format!("https://{host}:{}/hello", srv.port);
        let err = http
            .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("address policy"), "{host}: {err}");
    }
    assert!(
        srv.seen.lock().unwrap().is_empty(),
        "no request reached the server"
    );
    // Opened, the same request goes through.
    gate.0.store(true, Ordering::SeqCst);
    let url = format!("https://shop.test:{}/hello", srv.port);
    let r = http
        .send(&req("GET", &url, &[], PreparedBody::None), &forced(&env))
        .await
        .unwrap();
    assert_eq!(r.http_version, "HTTP/3");
}

#[tokio::test]
async fn the_address_filter_applies_to_an_alt_svc_upgrade() {
    let env = env();
    let h3 = h3_server(&env.pki).await;
    let tcp = tcp_with_alt_svc(&env.pki, h3.port).await;
    let gate = Arc::new(Gate(AtomicBool::new(true)));
    let http = HttpClient::default().with_address_filter(gate.clone());
    aliased(&http);
    let url = format!("https://shop.test:{tcp}/hello");
    let first = http
        .send(&req("GET", &url, &[], PreparedBody::None), &auto(&env))
        .await
        .unwrap();
    assert_eq!(first.http_version, "HTTP/1.1");
    // The address is refused from now on: QUIC must not be dialed. (The request may still
    // finish over the already-open TCP connection, which was checked when it was made.)
    gate.0.store(false, Ordering::SeqCst);
    let second = http
        .send(&req("GET", &url, &[], PreparedBody::None), &auto(&env))
        .await;
    if let Ok(r) = second {
        assert_eq!(r.http_version, "HTTP/1.1");
    }
    assert!(
        h3.seen.lock().unwrap().is_empty(),
        "no QUIC packet reached the server"
    );
}
