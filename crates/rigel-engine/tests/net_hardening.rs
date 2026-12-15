//! Redirect credential hygiene, mTLS scoping, response caps, relative TLS
//! paths and connect timeouts, against in-process servers.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType,
};
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest};
use rigel_model::{ClientCert, NetworkSettings, RequestSettings, TlsSettings};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

type Log = Arc<Mutex<Vec<String>>>;

struct Ca {
    issuer: Issuer<'static, KeyPair>,
    der: CertificateDer<'static>,
    pem: String,
}

struct Leaf {
    der: CertificateDer<'static>,
    key_der: Vec<u8>,
    cert_pem: String,
    key_pem: String,
}

fn make_ca() -> Ca {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(DnType::CommonName, "Rigel Test CA");
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key).unwrap();
    Ca {
        der: cert.der().clone(),
        pem: cert.pem(),
        issuer: Issuer::new(params, key),
    }
}

fn make_leaf(ca: &Ca, cn: &str) -> Leaf {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name.push(DnType::CommonName, cn);
    params.subject_alt_names = vec![
        SanType::DnsName("localhost".try_into().unwrap()),
        SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    ];
    let cert = params.signed_by(&key, &ca.issuer).unwrap();
    Leaf {
        der: cert.der().clone(),
        key_der: key.serialize_der(),
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

/// Server config; `client_ca` Some = client certificates are optional.
fn server_config(leaf: &Leaf, client_ca: Option<&Ca>) -> rustls::ServerConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap();
    let builder = match client_ca {
        Some(ca) => {
            let mut roots = RootCertStore::empty();
            roots.add(ca.der.clone()).unwrap();
            builder.with_client_cert_verifier(
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                    .allow_unauthenticated()
                    .build()
                    .unwrap(),
            )
        }
        None => builder.with_no_client_auth(),
    };
    builder
        .with_single_cert(
            vec![leaf.der.clone()],
            PrivateKeyDer::from(PrivatePkcs8KeyDer::from(leaf.key_der.clone())),
        )
        .unwrap()
}

async fn read_head<S: AsyncReadExt + Unpin>(s: &mut S) -> Option<String> {
    let mut buf = Vec::new();
    loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            return Some(String::from_utf8_lossy(&buf[..i]).into_owned());
        }
        let mut tmp = [0u8; 2048];
        let n = s.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

/// Handler: request head and `has_client_cert` -> full raw response.
type Handler = Arc<dyn Fn(&str, bool) -> String + Send + Sync>;

/// Plain HTTP server; one response per connection.
async fn raw_server(log: Log, h: Handler) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let (log, h) = (log.clone(), h.clone());
            tokio::spawn(async move {
                if let Some(head) = read_head(&mut s).await {
                    let resp = h(&head, false);
                    log.lock().unwrap().push(head);
                    let _ = s.write_all(resp.as_bytes()).await;
                    let _ = s.shutdown().await;
                }
            });
        }
    });
    port
}

/// HTTPS server with the same handler contract.
async fn tls_raw_server(cfg: rustls::ServerConfig, log: Log, h: Handler) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let acceptor = TlsAcceptor::from(Arc::new(cfg));
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = l.accept().await else {
                return;
            };
            let (acceptor, log, h) = (acceptor.clone(), log.clone(), h.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let has_cert = tls.get_ref().1.peer_certificates().is_some();
                if let Some(head) = read_head(&mut tls).await {
                    let resp = h(&head, has_cert);
                    log.lock().unwrap().push(head);
                    let _ = tls.write_all(resp.as_bytes()).await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    port
}

fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn redirect(to: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn req(url: &str, headers: &[(&str, &str)]) -> PreparedRequest {
    PreparedRequest {
        method: "GET".into(),
        url: url.into(),
        headers: headers
            .iter()
            .map(|(k, v)| rigel_script::Header {
                key: (*k).into(),
                value: (*v).into(),
            })
            .collect(),
        body: PreparedBody::None,
    }
}

fn lower(log: &Log) -> String {
    log.lock().unwrap().join("\n---\n").to_ascii_lowercase()
}

fn write(dir: &Path, name: &str, content: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, content).unwrap();
    p.to_string_lossy().into_owned()
}

fn trust(ca_path: String) -> TlsSettings {
    TlsSettings {
        ca_bundles: vec![ca_path],
        replace_system_roots: true,
        ..TlsSettings::default()
    }
}

const CREDS: &[(&str, &str)] = &[
    ("Authorization", "AWS4-HMAC-SHA256 Credential=secret"),
    ("X-Amz-Security-Token", "session-token-123"),
    ("X-Api-Key", "key-123"),
    ("X-Trace", "keepme"),
];

// B3: fail-before: reqwest's default policy only strips Authorization/Cookie,
// so X-Amz-Security-Token and X-Api-Key reached the foreign host.
#[tokio::test]
async fn cross_origin_redirect_strips_every_credential_header() {
    let target_log = Log::default();
    let b = raw_server(target_log.clone(), Arc::new(|_, _| ok("b"))).await;
    // "localhost" vs "127.0.0.1": a different origin.
    let to = format!("http://localhost:{b}/x");
    let a = raw_server(Log::default(), Arc::new(move |_, _| redirect(&to))).await;
    let r = HttpClient::default()
        .send(
            &req(&format!("http://127.0.0.1:{a}/"), CREDS),
            &RequestSettings::default(),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    let seen = lower(&target_log);
    assert!(seen.contains("x-trace: keepme"), "{seen}");
    for h in ["authorization", "x-amz-security-token", "x-api-key"] {
        assert!(!seen.contains(h), "{h} leaked: {seen}");
    }
}

#[tokio::test]
async fn same_origin_redirect_keeps_headers() {
    let log = Log::default();
    let b = raw_server(
        log.clone(),
        Arc::new(|head, _| {
            if head.starts_with("GET /start") {
                redirect("/next")
            } else {
                ok("done")
            }
        }),
    )
    .await;
    let r = HttpClient::default()
        .send(
            &req(&format!("http://127.0.0.1:{b}/start"), CREDS),
            &RequestSettings::default(),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    let seen = lower(&log);
    assert_eq!(seen.matches("x-api-key: key-123").count(), 2, "{seen}");
}

// B3: fail-before: the https -> http redirect was followed.
#[tokio::test]
async fn https_to_http_redirect_refused_with_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let leaf = make_leaf(&ca, "server");
    let ca_path = write(dir.path(), "ca.pem", &ca.pem);
    let plain_log = Log::default();
    let plain = raw_server(plain_log.clone(), Arc::new(|_, _| ok("plain"))).await;
    let to = format!("http://127.0.0.1:{plain}/");
    let tls = tls_raw_server(
        server_config(&leaf, None),
        Log::default(),
        Arc::new(move |_, _| redirect(&to)),
    )
    .await;
    let url = format!("https://localhost:{tls}/");
    let s = RequestSettings {
        network: Some(NetworkSettings {
            tls: trust(ca_path),
            ..NetworkSettings::default()
        }),
        ..RequestSettings::default()
    };
    let http = HttpClient::default();
    let err = http
        .send(&req(&url, &[("X-Api-Key", "k")]), &s)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("https to http"), "{err}");
    assert!(plain_log.lock().unwrap().is_empty());
    // Without credentials the downgrade is followed as before.
    let r = http.send(&req(&url, &[]), &s).await.unwrap();
    assert_eq!(r.status, 200);
}

// B1: fail-before: the client built for the first URL carried the
// certificate to every redirect target.
#[tokio::test]
async fn mtls_certificate_not_offered_to_redirect_target() {
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let leaf = make_leaf(&ca, "server");
    let client = make_leaf(&ca, "client");
    let ca_path = write(dir.path(), "ca.pem", &ca.pem);
    let cert_path = write(dir.path(), "c.pem", &client.cert_pem);
    let key_path = write(dir.path(), "c.key", &client.key_pem);
    let report: Handler = Arc::new(|_, has| ok(&format!("cert={has}")));
    let target = tls_raw_server(server_config(&leaf, Some(&ca)), Log::default(), report).await;
    let to = format!("https://127.0.0.1:{target}/");
    let origin = tls_raw_server(
        server_config(&leaf, Some(&ca)),
        Log::default(),
        Arc::new(move |_, _| redirect(&to)),
    )
    .await;
    let net = |pattern: &str| NetworkSettings {
        tls: TlsSettings {
            client_certs: vec![ClientCert {
                host: pattern.into(),
                cert_path: cert_path.clone(),
                key_path: Some(key_path.clone()),
                passphrase: None,
            }],
            ..trust(ca_path.clone())
        },
        ..NetworkSettings::default()
    };
    let s = |p: &str| RequestSettings {
        network: Some(net(p)),
        ..RequestSettings::default()
    };
    let http = HttpClient::default();
    // Certificate scoped to "localhost": the 127.0.0.1 redirect target gets none.
    let r = http
        .send(
            &req(&format!("https://localhost:{origin}/"), &[]),
            &s("localhost"),
        )
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&r.body), "cert=false");
    // Control: a pattern covering the target does present it.
    let r = http
        .send(&req(&format!("https://localhost:{origin}/"), &[]), &s("*"))
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&r.body), "cert=true");
}

// B2: fail-before: no cap existed (the setter does not compile on old code).
#[tokio::test]
async fn response_body_is_capped() {
    let big = "x".repeat(5000);
    let b2 = big.clone();
    let with_len = raw_server(Log::default(), Arc::new(move |_, _| ok(&b2))).await;
    // No Content-Length: close-delimited body, caught while streaming.
    let streamed = raw_server(
        Log::default(),
        Arc::new(move |_, _| format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{big}")),
    )
    .await;
    let http = HttpClient::default();
    http.set_max_response_bytes(1000);
    for port in [with_len, streamed] {
        let err = http
            .send(
                &req(&format!("http://127.0.0.1:{port}/"), &[]),
                &RequestSettings::default(),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{err}");
    }
    http.set_max_response_bytes(10_000);
    let r = http
        .send(
            &req(&format!("http://127.0.0.1:{with_len}/"), &[]),
            &RequestSettings::default(),
        )
        .await
        .unwrap();
    assert_eq!(r.body, Bytes::from("x".repeat(5000)));
}

// B2: fail-before: no connect timeout setter/behaviour. A local server accepts the TCP
// connection and never answers the TLS ClientHello, so the connect phase (TCP + TLS) can
// only end by the connect timeout: 200 ms here, 30 s by default. Nothing leaves the
// machine (RIGEL-AUDIT-055).
#[tokio::test]
async fn connect_timeout_applies() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let held = Arc::new(Mutex::new(Vec::new()));
    let keep = held.clone();
    tokio::spawn(async move {
        // Hold each connection open; never read or write.
        while let Ok((s, _)) = listener.accept().await {
            keep.lock().unwrap().push(s);
        }
    });
    let http = HttpClient::default();
    http.set_connect_timeout(Duration::from_millis(200));
    let t = Instant::now();
    let res = tokio::time::timeout(
        Duration::from_secs(10),
        http.send(
            &req(&format!("https://127.0.0.1:{port}/"), &[]),
            &RequestSettings::default(),
        ),
    )
    .await
    .expect("still connecting after 10 s: the connect timeout was not applied");
    let took = t.elapsed();
    let err = res.unwrap_err().to_string();
    assert!(err.contains("timed out"), "not a connect timeout: {err}");
    assert!(
        took >= Duration::from_millis(150) && took < Duration::from_secs(5),
        "{took:?}"
    );
    assert!(!held.lock().unwrap().is_empty(), "never reached the server");
}

// B8: fail-before: `set_base_dir` did not exist; relative paths were read
// against the process working directory.
#[tokio::test]
async fn relative_tls_paths_resolve_against_base_dir() {
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let leaf = make_leaf(&ca, "server");
    write(dir.path(), "ca.pem", &ca.pem);
    let port = tls_raw_server(
        server_config(&leaf, None),
        Log::default(),
        Arc::new(|_, _| ok("hi")),
    )
    .await;
    let http = HttpClient::default();
    http.set_base_dir(dir.path().to_owned());
    let s = RequestSettings {
        network: Some(NetworkSettings {
            tls: trust("ca.pem".into()),
            ..NetworkSettings::default()
        }),
        ..RequestSettings::default()
    };
    let r = http
        .send(&req(&format!("https://localhost:{port}/"), &[]), &s)
        .await
        .unwrap();
    assert_eq!(r.status, 200);
}
