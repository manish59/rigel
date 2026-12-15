//! Infrastructure checks (DNS, TCP, TLS, HTTP health) and auth-security tests.
//! No external network: a fake DNS responder, local sockets and a local TLS server.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType,
};
use rigel_engine::HttpClient;
use rigel_engine::checks::authsec::{AuthTestOptions, VariantKind, run_auth_tests};
use rigel_engine::checks::{self, HealthExpect, TlsOptions};
use rigel_engine::single::SendOptions;
use rigel_model::fs::{load_collection, save_collection_meta, save_request};
use rigel_model::{
    Auth, CollectionMeta, Environment, JwtAlgorithm, JwtAuth, Request, Scripts, Variable,
};
use rigel_script::{Engines, TestStatus};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, UdpSocket};
use tokio_rustls::TlsAcceptor;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ---------------------------------------------------------------------------
// DNS: a tiny in-process responder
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

fn answer(qname: &str, qtype: u16) -> Option<Vec<Vec<u8>>> {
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
        ("example.test", 16) => {
            let txt = b"v=spf1 -all";
            let mut d = vec![txt.len() as u8];
            d.extend_from_slice(txt);
            Some(vec![rr(16, 60, &d)])
        }
        ("_sip._tcp.example.test", 33) => {
            let mut d = Vec::new();
            for n in [1u16, 5, 5060] {
                d.extend_from_slice(&n.to_be_bytes());
            }
            d.extend(name_wire("sip.example.test"));
            Some(vec![rr(33, 30, &d)])
        }
        ("example.test", 257) => {
            let mut d = vec![0u8, 5];
            d.extend_from_slice(b"issue");
            d.extend_from_slice(b"ca.example.test");
            Some(vec![rr(257, 900, &d)])
        }
        ("empty.example.test", _) => Some(vec![]),
        _ => None,
    }
}

fn respond(q: &[u8]) -> Option<Vec<u8>> {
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
    let qtype = u16::from_be_bytes([q[i + 1], q[i + 2]]);
    let qname = labels.join(".");
    let ans = answer(&qname, qtype);
    let mut out = q[..2].to_vec();
    let rcode = if ans.is_none() { 3 } else { 0 };
    out.extend_from_slice(&[0x81, 0x80 | rcode]);
    out.extend_from_slice(&[0, 1]);
    let n = ans.as_ref().map_or(0, Vec::len) as u16;
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&q[12..qend]);
    for a in ans.unwrap_or_default() {
        out.extend(a);
    }
    Some(out)
}

async fn fake_dns() -> String {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 512];
        loop {
            let Ok((n, from)) = sock.recv_from(&mut buf).await else {
                return;
            };
            if let Some(r) = respond(&buf[..n]) {
                let _ = sock.send_to(&r, from).await;
            }
        }
    });
    addr.to_string()
}

const T: Duration = Duration::from_secs(3);

#[tokio::test]
async fn dns_a_records_with_ttls() {
    let r = fake_dns().await;
    let out = checks::dns("api.example.test", "A", Some(&r), T)
        .await
        .unwrap();
    assert_eq!(out.status, "ok");
    assert!(out.found);
    let mut ips: Vec<_> = out
        .records
        .iter()
        .map(|r| (r.data.clone(), r.ttl))
        .collect();
    ips.sort();
    assert_eq!(
        ips,
        vec![("192.0.2.7".into(), 300), ("192.0.2.8".into(), 120)]
    );
    assert_eq!(out.min_ttl, Some(120));
    assert_eq!(out.resolver, r);
}

#[tokio::test]
async fn dns_mx_txt_srv_caa() {
    let r = fake_dns().await;
    let mx = checks::dns("example.test", "mx", Some(&r), T)
        .await
        .unwrap();
    assert_eq!(mx.records[0].priority, Some(10));
    assert_eq!(mx.records[0].data, "mail.example.test.");
    let txt = checks::dns("example.test", "TXT", Some(&r), T)
        .await
        .unwrap();
    assert_eq!(txt.records[0].data, "v=spf1 -all");
    assert_eq!(txt.records[0].ttl, 60);
    let srv = checks::dns("_sip._tcp.example.test", "SRV", Some(&r), T)
        .await
        .unwrap();
    let s = &srv.records[0];
    assert_eq!(
        (s.priority, s.weight, s.port),
        (Some(1), Some(5), Some(5060))
    );
    let caa = checks::dns("example.test", "CAA", Some(&r), T)
        .await
        .unwrap();
    assert!(caa.found, "{caa:?}");
    assert!(caa.records[0].data.contains("ca.example.test"));
}

#[tokio::test]
async fn dns_nxdomain_nodata_and_bad_input() {
    let r = fake_dns().await;
    let nx = checks::dns("nope.example.test", "A", Some(&r), T)
        .await
        .unwrap();
    assert_eq!(nx.status, "nxdomain");
    assert!(!nx.found);
    let empty = checks::dns("empty.example.test", "A", Some(&r), T)
        .await
        .unwrap();
    assert_eq!(empty.status, "nodata");
    assert!(checks::dns("x", "BOGUS", Some(&r), T).await.is_err());
    assert!(checks::dns("x", "A", Some("not-an-ip"), T).await.is_err());
}

#[tokio::test]
async fn dns_unreachable_resolver_reports_error() {
    // A bound socket that never answers.
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap().to_string();
    let out = checks::dns("a.test", "A", Some(&addr), Duration::from_millis(300))
        .await
        .unwrap();
    assert_eq!(out.status, "error");
    assert!(out.error.is_some());
}

// ---------------------------------------------------------------------------
// TCP
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tcp_open_and_closed() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let open = checks::tcp("127.0.0.1", port, T).await;
    assert!(open.open, "{open:?}");
    assert_eq!(open.status, "open");
    assert!(open.connect_ms >= 0.0);
    drop(l);
    let closed = checks::tcp("127.0.0.1", port, T).await;
    assert!(!closed.open);
    assert_eq!(closed.status, "closed");
    assert!(closed.error.is_some());
}

// ---------------------------------------------------------------------------
// TLS
// ---------------------------------------------------------------------------

struct Pki {
    issuer: Issuer<'static, KeyPair>,
    ca_der: CertificateDer<'static>,
}

fn make_ca() -> Pki {
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(DnType::CommonName, "Rigel Test CA");
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key).unwrap();
    Pki {
        ca_der: cert.der().clone(),
        issuer: Issuer::new(params, key),
    }
}

async fn tls_server(pki: &Pki, expired: bool) -> u16 {
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    params.subject_alt_names = vec![
        SanType::DnsName("localhost".try_into().unwrap()),
        SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    ];
    if expired {
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(2021, 1, 1);
    }
    let cert = params.signed_by(&key, &pki.issuer).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = TlsAcceptor::from(Arc::new(cfg));
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let a = acceptor.clone();
            tokio::spawn(async move {
                let _ = a.accept(tcp).await;
            });
        }
    });
    port
}

#[tokio::test]
async fn tls_inspect_reports_chain_protocol_and_trust() {
    let pki = make_ca();
    let port = tls_server(&pki, false).await;
    let opts = TlsOptions {
        timeout: Some(T),
        extra_roots: vec![pki.ca_der.to_vec()],
        ..Default::default()
    };
    let r = checks::tls("localhost", port, &opts).await.unwrap();
    assert_eq!(r.protocol, "TLSv1.3");
    assert!(r.cipher.starts_with("TLS13_"), "{}", r.cipher);
    assert!(r.trusted, "{:?}", r.verify_error);
    assert!(r.hostname_match);
    assert!(!r.ocsp_stapled);
    let leaf = &r.chain[0];
    assert_eq!(leaf.subject, "CN=localhost");
    assert_eq!(leaf.issuer, "CN=Rigel Test CA");
    assert!(leaf.sans.contains(&"localhost".to_owned()));
    assert!(leaf.sans.contains(&"127.0.0.1".to_owned()));
    assert_eq!(leaf.key_type, "EC P-256");
    assert_eq!(leaf.signature_algorithm, "ecdsa-with-SHA256");
    assert!(!leaf.is_ca && !leaf.self_signed);
    assert!(r.days_left > 365 * 100, "default rcgen validity is long");
    assert_eq!(leaf.sha256.len(), 64);
    assert!(leaf.not_before.ends_with('Z'));
}

#[tokio::test]
async fn tls_untrusted_wrong_host_and_expired_are_reported_not_hidden() {
    let pki = make_ca();
    let port = tls_server(&pki, false).await;
    // No extra root: the private CA is not trusted, and the verdict says so.
    let untrusted = checks::tls("localhost", port, &TlsOptions::default())
        .await
        .unwrap();
    assert!(!untrusted.trusted);
    assert!(untrusted.verify_error.is_some());
    assert!(untrusted.hostname_match);
    // Trusted CA but a name the certificate does not cover.
    let wrong = checks::tls(
        "127.0.0.1",
        port,
        &TlsOptions {
            sni: Some("other.test".into()),
            extra_roots: vec![pki.ca_der.to_vec()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(!wrong.hostname_match);
    assert!(!wrong.trusted);

    let expired_port = tls_server(&pki, true).await;
    let exp = checks::tls(
        "localhost",
        expired_port,
        &TlsOptions {
            extra_roots: vec![pki.ca_der.to_vec()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(exp.days_left < 0);
    assert!(!exp.trusted);
}

#[tokio::test]
async fn tls_against_closed_port_errors() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    assert!(
        checks::tls("127.0.0.1", port, &TlsOptions::default())
            .await
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// HTTP health and probe policy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_health_expectations() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_string("status: UP"))
        .mount(&server)
        .await;
    let http = HttpClient::default();
    let url = format!("{}/health", server.uri());
    let ok = checks::http_health(&http, &url, &HealthExpect::default(), None).await;
    assert!(ok.ok, "{ok:?}");
    let strict = HealthExpect {
        status: vec![204],
        body_contains: Some("DOWN".into()),
        ..Default::default()
    };
    let bad = checks::http_health(&http, &url, &strict, None).await;
    assert!(!bad.ok);
    assert_eq!(bad.failures.len(), 2);
    let missing = checks::http_health(
        &http,
        &format!("{}/nope", server.uri()),
        &HealthExpect::default(),
        None,
    )
    .await;
    assert_eq!(missing.status, Some(404));
    assert!(!missing.ok);
}

#[derive(Debug)]
struct DenyAll;
impl rigel_engine::single::SendGuard for DenyAll {
    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        Err(format!("policy denies {method} {url}"))
    }
}

#[tokio::test]
async fn probes_consult_the_send_guard() {
    let guard: Arc<dyn rigel_engine::single::SendGuard> = Arc::new(DenyAll);
    for arg in [
        serde_json::json!({"op": "dns", "name": "a.test"}),
        serde_json::json!({"op": "tcp", "host": "a.test", "port": 80}),
        serde_json::json!({"op": "tls", "host": "a.test", "port": 443}),
    ] {
        let e = checks::probe(arg, Some(&guard), T).await.unwrap_err();
        assert!(e.starts_with("policy denies"), "{e}");
    }
    // Allowed (no guard): tcp to a closed port is a result, not an error.
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let v = checks::probe(
        serde_json::json!({"op": "tcp", "host": "127.0.0.1", "port": port}),
        None,
        T,
    )
    .await
    .unwrap();
    assert_eq!(v["open"], true);
    assert!(
        checks::probe(serde_json::json!({"op": "x"}), None, T)
            .await
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// Auth-security tests
// ---------------------------------------------------------------------------

fn var(k: &str, v: &str) -> Variable {
    Variable {
        description: Default::default(),
        key: k.into(),
        value: v.into(),
        secret: false,
        enabled: true,
    }
}

fn env(name: &str, token: &str) -> Environment {
    Environment {
        name: name.into(),
        color: None,
        variables: vec![var("token", token)],
        hosts: Default::default(),
    }
}

fn write_collection(root: &Path, base: &str, auth: Auth) -> rigel_model::Collection {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            name: "Sec".into(),
            format: 1,
            description: None,
            auth,
            scripts: Scripts::default(),
            git: Default::default(),
        },
    )
    .unwrap();
    let r = Request::new("Get order", "GET", format!("{base}/orders/a-1"));
    save_request(&root.join("orders/get.req.toml"), &r).unwrap();
    let mut open = Request::new("Health", "GET", format!("{base}/health"));
    open.auth = Auth::None;
    save_request(&root.join("health.req.toml"), &open).unwrap();
    load_collection(root).unwrap()
}

fn bearer() -> Auth {
    Auth::Bearer {
        token: "{{token}}".into(),
    }
}

/// An API that checks the bearer token against a fixed set.
async fn api(accepted: &[&str]) -> MockServer {
    let server = MockServer::start().await;
    let accepted: Vec<String> = accepted.iter().map(|s| format!("Bearer {s}")).collect();
    Mock::given(method("GET"))
        .and(path("/orders/a-1"))
        .respond_with(move |req: &wiremock::Request| {
            let ok = req
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| accepted.iter().any(|a| a == v));
            ResponseTemplate::new(if ok { 200 } else { 401 })
        })
        .mount(&server)
        .await;
    server
}

fn opts(a: &str) -> AuthTestOptions {
    let base = SendOptions {
        environment: Some(env("userA", a)),
        ..Default::default()
    };
    AuthTestOptions::new(base)
}

fn outcome(
    report: &rigel_engine::checks::authsec::AuthTestReport,
    kind: VariantKind,
) -> &rigel_engine::checks::authsec::VariantOutcome {
    report.variants.iter().find(|v| v.kind == kind).unwrap()
}

#[tokio::test]
async fn secure_api_passes_every_negative_variant() {
    let server = api(&["tok-a"]).await;
    let dir = project_dir();
    let c = write_collection(dir.path(), &server.uri(), bearer());
    let mut o = opts("tok-a");
    o.other = Some(env("userB", "tok-b"));
    o.wrong_scope_token = Some("tok-readonly".into());
    let report = run_auth_tests(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        &o,
    )
    .await;

    assert_eq!(report.unauthenticated_requests, 1, "Health has no auth");
    assert!(report.success(), "{:#?}", report.variants);
    for k in [
        VariantKind::NoCredentials,
        VariantKind::MalformedToken,
        VariantKind::WrongScope,
        VariantKind::Idor,
    ] {
        let v = outcome(&report, k);
        assert!(v.passed, "{k:?}: {v:?}");
        assert_eq!(v.status, Some(401));
    }
    // Bearer "tok-a" is not a JWT, so the expired-JWT variant does not apply.
    assert!(outcome(&report, VariantKind::ExpiredJwt).skipped.is_some());
    let r = &report.summary.results[0];
    assert_eq!(r.name, "Get order [no_credentials]");
    assert_eq!(report.summary.stats.tests_failed, 0);
    assert_eq!(report.summary.stats.tests_passed, 4);
    assert_eq!(report.summary.stats.tests_skipped, 1);
    // Failing nothing means the real send saw the stripped/changed credentials.
    let received = server.received_requests().await.unwrap();
    assert!(
        received
            .iter()
            .any(|r| !r.headers.contains_key("authorization"))
    );
    assert!(received.iter().any(|r| {
        r.headers
            .get("authorization")
            .is_some_and(|v| v == "Bearer tok-b")
    }));
}

#[tokio::test]
async fn idor_is_detected_when_other_users_token_is_accepted() {
    // Leaky: any valid user may read order a-1.
    let server = api(&["tok-a", "tok-b"]).await;
    let dir = project_dir();
    let c = write_collection(dir.path(), &server.uri(), bearer());
    let mut o = opts("tok-a");
    o.other = Some(env("userB", "tok-b"));
    let report = run_auth_tests(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        &o,
    )
    .await;
    assert!(!report.success());
    let idor = outcome(&report, VariantKind::Idor);
    assert!(!idor.passed);
    assert_eq!(idor.status, Some(200));
    let res = report
        .summary
        .results
        .iter()
        .find(|r| r.name.ends_with("[idor]"))
        .unwrap();
    assert_eq!(res.tests[0].status, TestStatus::Failed);
    assert!(res.tests[0].error.as_ref().unwrap().contains("got 200"));
    assert_eq!(report.summary.stats.tests_failed, 1);
    assert!(outcome(&report, VariantKind::NoCredentials).passed);
}

#[tokio::test]
async fn expectations_are_configurable() {
    let server = api(&["tok-a"]).await;
    let dir = project_dir();
    let c = write_collection(dir.path(), &server.uri(), bearer());
    let mut o = opts("tok-a");
    o.kinds = vec![VariantKind::NoCredentials];
    o.expect = vec![403];
    let report = run_auth_tests(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        &o,
    )
    .await;
    assert!(!report.success(), "401 is not 403");
    o.expect_by_kind
        .insert(VariantKind::NoCredentials, vec![401]);
    let report = run_auth_tests(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        &o,
    )
    .await;
    assert!(report.success());
    assert_eq!(report.variants.len(), 1);
}

#[tokio::test]
async fn expired_jwt_is_resigned_with_the_configured_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/orders/a-1"))
        .respond_with(|req: &wiremock::Request| {
            let tok = req
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .and_then(|t| checks::jwt::decode(t).ok());
            let exp = tok.as_ref().and_then(|d| d.payload["exp"].as_i64());
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            ResponseTemplate::new(match exp {
                Some(e) if e > now => 200,
                _ => 401,
            })
        })
        .mount(&server)
        .await;
    let dir = project_dir();
    let jwt = Auth::Jwt(JwtAuth {
        algorithm: JwtAlgorithm::HS256,
        secret: "s3cret".into(),
        payload: r#"{"sub":"a","exp":4102444800}"#.into(),
        ..Default::default()
    });
    let c = write_collection(dir.path(), &server.uri(), jwt);
    let mut o = opts("unused");
    o.kinds = vec![VariantKind::ExpiredJwt];
    let report = run_auth_tests(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        &o,
    )
    .await;
    assert!(report.success(), "{:#?}", report.variants);
    let v = outcome(&report, VariantKind::ExpiredJwt);
    assert!(v.note.contains("re-signed"), "{}", v.note);
    let sent = server.received_requests().await.unwrap();
    let tok = sent[0]
        .headers
        .get("authorization")
        .unwrap()
        .to_str()
        .unwrap();
    let d = checks::jwt::decode(tok.strip_prefix("Bearer ").unwrap()).unwrap();
    assert_eq!(d.header["alg"], "HS256");
    assert!(d.payload["exp"].as_i64().unwrap() < 4_000_000_000);
    assert_eq!(d.payload["sub"], "a");
}

#[tokio::test]
async fn expired_bearer_jwt_without_key_is_unsigned() {
    let token = checks::jwt::expired_unsigned(None, 4_102_444_800);
    // A far-future token to forge from.
    let future = {
        let (t, _) = checks::jwt::expired_resigned(
            &checks::jwt::decode(&token).unwrap(),
            None,
            4_102_444_800,
        );
        t
    };
    let server = api(&[]).await;
    let dir = project_dir();
    let c = write_collection(dir.path(), &server.uri(), Auth::Bearer { token: future });
    let mut o = opts("x");
    o.kinds = vec![VariantKind::ExpiredJwt];
    let report = run_auth_tests(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        &o,
    )
    .await;
    let v = outcome(&report, VariantKind::ExpiredJwt);
    assert!(v.passed, "{v:?}");
    assert!(v.note.contains("unsigned"), "{}", v.note);
}

#[tokio::test]
async fn idor_skipped_without_variables_or_second_user() {
    let server = api(&["fixed"]).await;
    let dir = project_dir();
    let c = write_collection(
        dir.path(),
        &server.uri(),
        Auth::Bearer {
            token: "fixed".into(),
        },
    );
    let mut o = opts("x");
    o.kinds = vec![VariantKind::Idor];
    let report = run_auth_tests(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        &o,
    )
    .await;
    assert!(
        outcome(&report, VariantKind::Idor)
            .skipped
            .as_ref()
            .unwrap()
            .contains("second user")
    );
    o.other = Some(env("userB", "b"));
    let report = run_auth_tests(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        &o,
    )
    .await;
    assert!(
        outcome(&report, VariantKind::Idor)
            .skipped
            .as_ref()
            .unwrap()
            .contains("no variable")
    );
    let _ = SocketAddr::from(([127, 0, 0, 1], 0));
}

// ---------------------------------------------------------------------------
// Script APIs through the real host
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ProbesOnly;
impl rigel_engine::single::SendGuard for ProbesOnly {
    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        if url.starts_with("http") {
            Ok(())
        } else {
            Err(format!("blocked {method}"))
        }
    }
}

#[tokio::test]
async fn pm_tcp_and_dns_run_through_the_runner_host_and_guard() {
    use rigel_engine::send_one;
    use rigel_model::{Script, ScriptLang};
    let server = api(&["x"]).await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let dns = fake_dns().await;
    let dir = project_dir();
    let c = write_collection(dir.path(), &server.uri(), Auth::None);
    let mut req = Request::new("Probe", "GET", format!("{}/orders/a-1", server.uri()));
    req.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: format!(
            r#"pm.test("tcp", async () => {{
                const r = await pm.tcp.check("127.0.0.1", {port}, {{ timeout: 1000 }});
                pm.expect(r.open).to.be.true;
            }});
            pm.test("dns", async () => {{
                const r = await pm.dns.resolve("api.example.test", "A", {{ resolver: "{dns}" }});
                pm.expect(r.records.map(x => x.data)).to.include("192.0.2.7");
            }});"#
        ),
    });
    let out = send_one(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        "orders/get.req.toml",
        &req,
        &SendOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(out.result.tests.len(), 2);
    for t in &out.result.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }

    let guarded = SendOptions {
        guard: Some(Arc::new(ProbesOnly)),
        ..Default::default()
    };
    let out = send_one(
        &HttpClient::default(),
        &Arc::new(Engines::default()),
        &c,
        "orders/get.req.toml",
        &req,
        &guarded,
    )
    .await
    .unwrap();
    assert!(
        out.result
            .tests
            .iter()
            .all(|t| t.status == TestStatus::Failed)
    );
    assert!(
        out.result.tests[0]
            .error
            .as_ref()
            .unwrap()
            .contains("blocked TCP")
    );
}

/// A temporary folder that is a Rigel project (bare `rigel-project.toml`; ADR 0030), so
/// collections saved in it load.
fn project_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "t".into(),
            id: "t".into(),
            ..Default::default()
        },
    )
    .unwrap();
    dir
}

/// RIGEL-AUDIT-099: `connect-insecure` asks only about `forbid_insecure_tls`; a guard that
/// knows only `check` allows it instead of judging it as a method named CONNECT-INSECURE
/// (the host was judged by the op before it). Other ops still reach `check`.
#[test]
fn connect_insecure_is_never_judged_as_a_method() {
    use rigel_engine::single::SendGuard as _;
    assert!(
        DenyAll
            .check_op("connect-insecure", "wss://a.test:443/")
            .is_ok()
    );
    assert!(
        DenyAll
            .check_op("item:websocket", "wss://a.test:443/")
            .is_err()
    );
}
