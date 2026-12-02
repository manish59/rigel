//! Proxies, custom CAs, mTLS, TLS/protocol policy and timing, all against
//! in-process servers (no internet).

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType,
};
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest};
use rigel_model::{
    ClientCert, HttpVersion, NetworkSettings, ProxyMode, ProxySettings, RequestSettings,
    TlsSettings, TlsVersion,
};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

// ---------------------------------------------------------------------------
// PKI
// ---------------------------------------------------------------------------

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

fn write(dir: &Path, name: &str, content: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, content).unwrap();
    p.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// Servers
// ---------------------------------------------------------------------------

async fn read_head<S: AsyncReadExt + Unpin>(s: &mut S, buf: &mut Vec<u8>) -> Option<String> {
    loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).into_owned();
            buf.drain(..i + 4);
            return Some(head);
        }
        let mut tmp = [0u8; 2048];
        let n = s.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn http_ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: text/plain\r\n\r\n{body}",
        body.len()
    )
}

/// HTTPS server. The body says whether the client presented a certificate.
async fn tls_server(cfg: rustls::ServerConfig) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = TlsAcceptor::from(Arc::new(cfg));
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
                let has_cert = tls.get_ref().1.peer_certificates().is_some();
                let version = tls.get_ref().1.protocol_version();
                let mut buf = Vec::new();
                while read_head(&mut tls, &mut buf).await.is_some() {
                    let body = format!("cert={has_cert} ver={version:?}");
                    if tls.write_all(http_ok(&body).as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

fn server_config(leaf: &Leaf, client_ca: Option<&Ca>) -> rustls::ServerConfig {
    // Explicit provider: the workspace links both ring and aws-lc-rs, so
    // rustls cannot pick a process default on its own.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("protocol versions");
    let builder = match client_ca {
        Some(ca) => {
            let mut roots = RootCertStore::empty();
            roots.add(ca.der.clone()).unwrap();
            builder.with_client_cert_verifier(
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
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

/// Plain HTTP server answering "plain".
async fn plain_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                while read_head(&mut s, &mut buf).await.is_some() {
                    if s.write_all(http_ok("plain").as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

type Log = Arc<Mutex<Vec<String>>>;

/// Forward/CONNECT HTTP proxy. With `auth`, requires `Proxy-Authorization`.
/// Plain requests are answered by the proxy itself with the request line.
async fn http_proxy(auth: Option<&'static str>, log: Log) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                while let Some(head) = read_head(&mut s, &mut buf).await {
                    let first = head.lines().next().unwrap_or("").to_owned();
                    log.lock().unwrap().push(first.clone());
                    if let Some(expected) = auth {
                        let ok = head.lines().any(|l| {
                            l.to_ascii_lowercase().starts_with("proxy-authorization:")
                                && l.contains(expected)
                        });
                        if !ok {
                            let _ = s
                                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"p\"\r\nContent-Length: 0\r\n\r\n")
                                .await;
                            continue;
                        }
                    }
                    if let Some(target) = first.strip_prefix("CONNECT ") {
                        let target = target.split(' ').next().unwrap_or("").to_owned();
                        let Ok(mut up) = TcpStream::connect(&target).await else {
                            return;
                        };
                        let _ = s
                            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                            .await;
                        let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
                        return;
                    }
                    let _ = s.write_all(http_ok(&first).as_bytes()).await;
                }
            });
        }
    });
    port
}

/// Minimal SOCKS5 server. Records `user:pass` (or "noauth") per connection.
async fn socks5_server(require_auth: bool, log: Log) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let log = log.clone();
            tokio::spawn(async move {
                let _ = socks5_conn(&mut s, require_auth, &log).await;
            });
        }
    });
    port
}

async fn socks5_conn(s: &mut TcpStream, require_auth: bool, log: &Log) -> std::io::Result<()> {
    let mut hdr = [0u8; 2];
    s.read_exact(&mut hdr).await?;
    let mut methods = vec![0u8; hdr[1] as usize];
    s.read_exact(&mut methods).await?;
    if require_auth {
        if !methods.contains(&2) {
            s.write_all(&[5, 0xff]).await?;
            return Ok(());
        }
        s.write_all(&[5, 2]).await?;
        let mut v = [0u8; 2];
        s.read_exact(&mut v).await?;
        let mut user = vec![0u8; v[1] as usize];
        s.read_exact(&mut user).await?;
        let mut pl = [0u8; 1];
        s.read_exact(&mut pl).await?;
        let mut pass = vec![0u8; pl[0] as usize];
        s.read_exact(&mut pass).await?;
        log.lock().unwrap().push(format!(
            "{}:{}",
            String::from_utf8_lossy(&user),
            String::from_utf8_lossy(&pass)
        ));
        s.write_all(&[1, 0]).await?;
    } else {
        s.write_all(&[5, 0]).await?;
        log.lock().unwrap().push("noauth".into());
    }
    let mut req = [0u8; 4];
    s.read_exact(&mut req).await?;
    let host = match req[3] {
        1 => {
            let mut ip = [0u8; 4];
            s.read_exact(&mut ip).await?;
            Ipv4Addr::from(ip).to_string()
        }
        3 => {
            let mut l = [0u8; 1];
            s.read_exact(&mut l).await?;
            let mut d = vec![0u8; l[0] as usize];
            s.read_exact(&mut d).await?;
            String::from_utf8_lossy(&d).into_owned()
        }
        _ => return Ok(()),
    };
    let mut p = [0u8; 2];
    s.read_exact(&mut p).await?;
    let port = u16::from_be_bytes(p);
    let mut up = TcpStream::connect((host.as_str(), port)).await?;
    s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    tokio::io::copy_bidirectional(s, &mut up).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn get(url: &str) -> PreparedRequest {
    PreparedRequest {
        method: "GET".into(),
        url: url.into(),
        headers: vec![],
        body: PreparedBody::None,
    }
}

fn settings(net: NetworkSettings) -> RequestSettings {
    RequestSettings {
        timeout_ms: Some(10_000),
        network: Some(net),
        ..RequestSettings::default()
    }
}

fn trust(ca_path: String) -> TlsSettings {
    TlsSettings {
        ca_bundles: vec![ca_path],
        replace_system_roots: true,
        ..TlsSettings::default()
    }
}

fn body(r: &rigel_engine::HttpResponse) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

// ---------------------------------------------------------------------------
// TLS: custom CA, mTLS, versions
// ---------------------------------------------------------------------------

#[tokio::test]
async fn custom_ca_trusts_self_signed_server() {
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let leaf = make_leaf(&ca, "server");
    let port = tls_server(server_config(&leaf, None)).await;
    let ca_path = write(dir.path(), "ca.pem", &ca.pem);
    let url = format!("https://localhost:{port}/");

    let http = HttpClient::default();
    // Untrusted without the CA.
    let denied = http
        .send(&get(&url), &RequestSettings::default())
        .await
        .unwrap_err();
    assert!(
        denied.to_string().to_lowercase().contains("certificate")
            || denied.to_string().contains("error")
    );

    // Trusted with the bundle (replace roots).
    let net = NetworkSettings {
        tls: trust(ca_path.clone()),
        ..NetworkSettings::default()
    };
    let r = http.send(&get(&url), &settings(net)).await.unwrap();
    assert_eq!(r.status, 200);

    // Trusted with the bundle added to the system roots.
    let net = NetworkSettings {
        tls: TlsSettings {
            ca_bundles: vec![ca_path],
            ..TlsSettings::default()
        },
        ..NetworkSettings::default()
    };
    assert_eq!(
        http.send(&get(&url), &settings(net)).await.unwrap().status,
        200
    );

    // verify_tls = false also works.
    let r = http
        .send(
            &get(&url),
            &RequestSettings {
                verify_tls: false,
                ..RequestSettings::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
}

#[tokio::test]
async fn bad_ca_bundle_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let junk = write(dir.path(), "junk.pem", "not a cert");
    let http = HttpClient::default();
    for path in [junk, "/nonexistent/ca.pem".to_owned()] {
        let net = NetworkSettings {
            tls: trust(path),
            ..NetworkSettings::default()
        };
        assert!(
            http.send(&get("https://localhost:1/"), &settings(net))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn mtls_client_certificate_per_host() {
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let server = make_leaf(&ca, "server");
    let client = make_leaf(&ca, "client");
    let port = tls_server(server_config(&server, Some(&ca))).await;
    let ca_path = write(dir.path(), "ca.pem", &ca.pem);
    let cert_path = write(dir.path(), "c.pem", &client.cert_pem);
    let key_path = write(dir.path(), "c.key", &client.key_pem);
    let url = format!("https://localhost:{port}/");
    let http = HttpClient::default();

    let with_cert = |host: &str| NetworkSettings {
        tls: TlsSettings {
            client_certs: vec![ClientCert {
                host: host.into(),
                cert_path: cert_path.clone(),
                key_path: Some(key_path.clone()),
                passphrase: None,
            }],
            ..trust(ca_path.clone())
        },
        ..NetworkSettings::default()
    };

    // Matching host pattern: the server sees the certificate.
    let r = http
        .send(&get(&url), &settings(with_cert("*")))
        .await
        .unwrap();
    assert!(body(&r).contains("cert=true"), "{}", body(&r));
    let r = http
        .send(&get(&url), &settings(with_cert("localhost")))
        .await
        .unwrap();
    assert!(body(&r).contains("cert=true"));

    // Non-matching pattern: no certificate is sent and the server refuses.
    let res = http
        .send(&get(&url), &settings(with_cert("other.example")))
        .await;
    if let Ok(r) = res {
        assert_ne!(r.status, 200);
    }
    // No identity at all: refused.
    let net = NetworkSettings {
        tls: trust(ca_path),
        ..NetworkSettings::default()
    };
    if let Ok(r) = http.send(&get(&url), &settings(net)).await {
        assert_ne!(r.status, 200);
    }
}

#[tokio::test]
async fn mtls_with_pkcs12_bundle() {
    use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKey, PrivateKeyChain};
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let server = make_leaf(&ca, "server");
    let client = make_leaf(&ca, "client");
    let port = tls_server(server_config(&server, Some(&ca))).await;

    let mut ks = KeyStore::new();
    ks.add_entry(
        "client",
        KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(
            vec![1u8],
            PrivateKey::from_der(&client.key_der).unwrap(),
            [Certificate::from_der(client.der.as_ref()).unwrap()],
        )),
    );
    let p12 = ks.writer("s3cret").write().unwrap();
    let p12_path = dir.path().join("c.p12");
    std::fs::write(&p12_path, p12).unwrap();

    let net = NetworkSettings {
        tls: TlsSettings {
            client_certs: vec![ClientCert {
                host: "localhost".into(),
                cert_path: p12_path.to_string_lossy().into_owned(),
                key_path: None,
                passphrase: Some("s3cret".into()),
            }],
            ..trust(write(dir.path(), "ca.pem", &ca.pem))
        },
        ..NetworkSettings::default()
    };
    let r = HttpClient::default()
        .send(
            &get(&format!("https://localhost:{port}/")),
            &settings(net.clone()),
        )
        .await
        .unwrap();
    assert!(body(&r).contains("cert=true"));

    // Wrong password is an error.
    let mut bad = net;
    bad.tls.client_certs[0].passphrase = Some("nope".into());
    assert!(
        HttpClient::default()
            .send(&get(&format!("https://localhost:{port}/")), &settings(bad))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn tls_min_version_and_http1_only() {
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let leaf = make_leaf(&ca, "server");
    let ca_path = write(dir.path(), "ca.pem", &ca.pem);

    // A TLS 1.2-only server.
    let mut cfg12 = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS12])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![leaf.der.clone()],
        PrivateKeyDer::from(PrivatePkcs8KeyDer::from(leaf.key_der.clone())),
    )
    .unwrap();
    cfg12.alpn_protocols = vec![b"http/1.1".to_vec()];
    let p12 = tls_server(cfg12).await;
    let p13 = tls_server(server_config(&leaf, None)).await;

    let net = |min| NetworkSettings {
        tls: TlsSettings {
            min_version: min,
            ..trust(ca_path.clone())
        },
        ..NetworkSettings::default()
    };
    let http = HttpClient::default();
    let u12 = format!("https://localhost:{p12}/");
    let u13 = format!("https://localhost:{p13}/");

    let r = http.send(&get(&u12), &settings(net(None))).await.unwrap();
    assert!(body(&r).contains("TLSv1_2"), "{}", body(&r));
    assert!(
        http.send(&get(&u12), &settings(net(Some(TlsVersion::V1_3))))
            .await
            .is_err(),
        "TLS 1.2 server must be refused when the minimum is 1.3"
    );
    let r = http
        .send(&get(&u13), &settings(net(Some(TlsVersion::V1_3))))
        .await
        .unwrap();
    assert!(body(&r).contains("TLSv1_3"));

    let mut h1 = net(None);
    h1.http_version = HttpVersion::Http1;
    let r = http.send(&get(&u13), &settings(h1)).await.unwrap();
    assert_eq!(r.http_version, "HTTP/1.1");
}

// ---------------------------------------------------------------------------
// Proxies
// ---------------------------------------------------------------------------

fn custom_proxy(url: String, user: Option<&str>, pass: Option<&str>) -> NetworkSettings {
    NetworkSettings {
        proxy: ProxySettings {
            mode: ProxyMode::Custom,
            url,
            username: user.map(Into::into),
            password: pass.map(Into::into),
            no_proxy: String::new(),
        },
        ..NetworkSettings::default()
    }
}

#[tokio::test]
async fn http_proxy_with_basic_auth() {
    let log: Log = Arc::default();
    // base64("alice:wonder")
    let port = http_proxy(Some("YWxpY2U6d29uZGVy"), log.clone()).await;
    let http = HttpClient::default();
    let target = "http://origin.invalid/path";

    // Missing credentials: 407.
    let r = http
        .send(
            &get(target),
            &settings(custom_proxy(format!("http://127.0.0.1:{port}"), None, None)),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 407);

    // Credentials through settings.
    let r = http
        .send(
            &get(target),
            &settings(custom_proxy(
                format!("http://127.0.0.1:{port}"),
                Some("alice"),
                Some("wonder"),
            )),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert!(
        body(&r).starts_with("GET http://origin.invalid/path"),
        "{}",
        body(&r)
    );

    // Credentials embedded in the URL.
    let r = http
        .send(
            &get(target),
            &settings(custom_proxy(
                format!("http://alice:wonder@127.0.0.1:{port}"),
                None,
                None,
            )),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
}

#[tokio::test]
async fn https_through_connect_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let leaf = make_leaf(&ca, "server");
    let origin = tls_server(server_config(&leaf, None)).await;
    let log: Log = Arc::default();
    let proxy = http_proxy(None, log.clone()).await;
    let mut net = custom_proxy(format!("http://127.0.0.1:{proxy}"), None, None);
    net.tls = trust(write(dir.path(), "ca.pem", &ca.pem));
    let r = HttpClient::default()
        .send(
            &get(&format!("https://localhost:{origin}/")),
            &settings(net),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("CONNECT localhost:")),
        "{:?}",
        log.lock().unwrap()
    );
}

#[tokio::test]
async fn socks5_proxy_with_and_without_auth() {
    let origin = plain_server().await;
    let url = format!("http://127.0.0.1:{origin}/");
    let http = HttpClient::default();

    let log: Log = Arc::default();
    let port = socks5_server(false, log.clone()).await;
    let r = http
        .send(
            &get(&url),
            &settings(custom_proxy(
                format!("socks5://127.0.0.1:{port}"),
                None,
                None,
            )),
        )
        .await
        .unwrap();
    assert_eq!(body(&r), "plain");
    assert_eq!(log.lock().unwrap().as_slice(), ["noauth"]);

    let log: Log = Arc::default();
    let port = socks5_server(true, log.clone()).await;
    let r = http
        .send(
            &get(&url),
            &settings(custom_proxy(
                format!("socks5://127.0.0.1:{port}"),
                Some("bob"),
                Some("pw"),
            )),
        )
        .await
        .unwrap();
    assert_eq!(body(&r), "plain");
    assert_eq!(log.lock().unwrap().as_slice(), ["bob:pw"]);
}

#[tokio::test]
async fn no_proxy_bypasses_and_mode_none_ignores_env() {
    let origin = plain_server().await;
    let url = format!("http://127.0.0.1:{origin}/");
    let http = HttpClient::default();

    // Dead proxy, but the target is on the bypass list: direct connection.
    let mut net = custom_proxy("http://127.0.0.1:9".into(), None, None);
    net.proxy.no_proxy = "127.0.0.1,.corp.example".into();
    assert_eq!(
        body(&http.send(&get(&url), &settings(net)).await.unwrap()),
        "plain"
    );

    // Same dead proxy without the bypass fails.
    let net = custom_proxy("http://127.0.0.1:9".into(), None, None);
    assert!(http.send(&get(&url), &settings(net)).await.is_err());

    // Mode none: direct.
    let net = NetworkSettings {
        proxy: ProxySettings {
            mode: ProxyMode::None,
            ..ProxySettings::default()
        },
        ..NetworkSettings::default()
    };
    assert_eq!(
        body(&http.send(&get(&url), &settings(net)).await.unwrap()),
        "plain"
    );

    // Custom mode without a URL is a clear error.
    let net = custom_proxy(String::new(), None, None);
    assert!(http.send(&get(&url), &settings(net)).await.is_err());
}

#[tokio::test]
async fn default_network_applies_and_request_overrides() {
    let origin = plain_server().await;
    let url = format!("http://127.0.0.1:{origin}/");
    let http = HttpClient::default();
    http.set_network(custom_proxy("http://127.0.0.1:9".into(), None, None));
    // Default network (dead proxy) breaks the request...
    assert!(
        http.send(&get(&url), &RequestSettings::default())
            .await
            .is_err()
    );
    // ...and the request's own settings replace it.
    let net = NetworkSettings {
        proxy: ProxySettings {
            mode: ProxyMode::None,
            ..ProxySettings::default()
        },
        ..NetworkSettings::default()
    };
    assert_eq!(
        body(&http.send(&get(&url), &settings(net)).await.unwrap()),
        "plain"
    );
}

// ---------------------------------------------------------------------------
// Timing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn timing_phases_fresh_then_reused() {
    let dir = tempfile::tempdir().unwrap();
    let ca = make_ca();
    let leaf = make_leaf(&ca, "server");
    let port = tls_server(server_config(&leaf, None)).await;
    let net = NetworkSettings {
        tls: trust(write(dir.path(), "ca.pem", &ca.pem)),
        ..NetworkSettings::default()
    };
    let http = HttpClient::default();
    let url = format!("https://localhost:{port}/");

    let first = http.send(&get(&url), &settings(net.clone())).await.unwrap();
    let t = &first.timing;
    assert!(!t.connection_reused);
    assert!(t.dns_ms > 0.0, "DNS for a hostname is measured: {t:?}");
    assert!(t.connect_ms > 0.0, "{t:?}");
    assert!(t.tls_ms > 0.0, "{t:?}");
    let sum = t.dns_ms + t.connect_ms + t.tls_ms + t.ttfb_ms;
    // Phases are consecutive slices of the time to headers.
    assert!(sum <= t.headers_ms as f64 + 1.0, "{t:?}");
    assert!(t.headers_ms <= t.total_ms);
    assert!(t.download_ms >= 0.0);

    let second = http.send(&get(&url), &settings(net)).await.unwrap();
    let t = &second.timing;
    assert!(
        t.connection_reused,
        "pooled connection must be reused: {t:?}"
    );
    assert_eq!((t.dns_ms, t.connect_ms, t.tls_ms), (0.0, 0.0, 0.0));
}

#[tokio::test]
async fn timing_plain_http_has_no_tls_phase() {
    let port = plain_server().await;
    let r = HttpClient::default()
        .send(
            &get(&format!("http://127.0.0.1:{port}/")),
            &RequestSettings::default(),
        )
        .await
        .unwrap();
    let t = &r.timing;
    assert!(!t.connection_reused);
    assert_eq!(t.tls_ms, 0.0);
    assert_eq!(t.dns_ms, 0.0, "IP literal needs no lookup");
    assert!(t.connect_ms > 0.0);
}

#[tokio::test]
async fn client_cache_is_reused_across_requests() {
    // Many requests over one cached client share one pooled connection.
    let port = plain_server().await;
    let http = HttpClient::default();
    let url = format!("http://127.0.0.1:{port}/");
    let mut reused = 0;
    for _ in 0..20 {
        let r = http
            .send(&get(&url), &RequestSettings::default())
            .await
            .unwrap();
        reused += usize::from(r.timing.connection_reused);
    }
    assert_eq!(reused, 19);
    let _ = Bytes::new();
}
