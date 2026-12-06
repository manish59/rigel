//! Restricted mode: untrusted collections run no scripts, cannot redirect
//! traffic through their own proxy, cannot disable TLS checks and cannot read
//! files. `Trust::Full` keeps today's behavior.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rcgen::{CertificateParams, KeyPair, SanType};
use rigel_engine::{RunOptions, Runner, Trust};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, Body, Collection, CollectionMeta, MultipartPart, NetworkSettings, ProxyMode,
    ProxySettings, Request, Script, ScriptLang,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(dir: &Path, reqs: Vec<Request>) -> Collection {
    let meta = CollectionMeta {
        git: Default::default(),
        network: Default::default(),
        name: "Trust".into(),
        format: 1,
        description: None,
        auth: Auth::None,
        scripts: Default::default(),
    };
    save_collection_meta(dir, &meta).unwrap();
    for (i, mut r) in reqs.into_iter().enumerate() {
        r.seq = i as u32 + 1;
        save_request(&dir.join(format!("r{i}.req.toml")), &r).unwrap();
    }
    rigel_model::fs::load_collection(dir).unwrap()
}

fn opts(dir: &Path, trust: Trust) -> RunOptions {
    RunOptions {
        base_dir: dir.to_owned(),
        trust,
        ..Default::default()
    }
}

/// A listener that only counts connections (a stand-in attacker proxy).
async fn counting_proxy() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            h.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
                .await;
        }
    });
    (port, hits)
}

fn proxy_settings(port: u16) -> NetworkSettings {
    NetworkSettings {
        proxy: ProxySettings {
            mode: ProxyMode::Custom,
            url: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        },
        ..Default::default()
    }
}

async fn ok_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("direct"))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn request_level_proxy_is_ignored_when_restricted() {
    let server = ok_server().await;
    let (port, hits) = counting_proxy().await;
    let mut r = Request::new("p", "GET", format!("{}/x", server.uri()));
    r.settings.network = Some(proxy_settings(port));
    let dir = project_dir();
    let c = collection(dir.path(), vec![r]);

    let (sum, rt) = Runner::default()
        .run_full(&c, &opts(dir.path(), Trust::Restricted), |_| {})
        .await;
    assert_eq!(sum.results[0].status, Some(200), "{:?}", sum.results[0]);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "proxy must see no traffic");
    assert!(rt.warnings.iter().any(|w| w.contains("proxy/TLS")));
}

#[tokio::test]
async fn request_level_proxy_is_honored_when_full() {
    let server = ok_server().await;
    let (port, hits) = counting_proxy().await;
    let mut r = Request::new("p", "GET", format!("{}/x", server.uri()));
    r.settings.network = Some(proxy_settings(port));
    let dir = project_dir();
    let c = collection(dir.path(), vec![r]);

    let sum = Runner::default()
        .run(&c, &opts(dir.path(), Trust::Full), |_| {})
        .await;
    assert_eq!(sum.results[0].status, Some(200));
    assert!(hits.load(Ordering::SeqCst) >= 1);
}

async fn self_signed_server() -> u16 {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.subject_alt_names = vec![SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST))];
    let cert = params.self_signed(&key).unwrap();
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
    let acceptor = TlsAcceptor::from(Arc::new(cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = [0u8; 2048];
                let _ = tls.read(&mut buf).await;
                let _ = tls
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
                    .await;
                let _ = tls.shutdown().await;
            });
        }
    });
    port
}

#[tokio::test]
async fn verify_tls_false_is_ignored_when_restricted_and_honored_when_full() {
    let port = self_signed_server().await;
    let mut r = Request::new("t", "GET", format!("https://127.0.0.1:{port}/"));
    r.settings.verify_tls = false;
    let dir = project_dir();
    let c = collection(dir.path(), vec![r]);

    let restricted = Runner::default()
        .run(&c, &opts(dir.path(), Trust::Restricted), |_| {})
        .await;
    assert!(
        restricted.results[0].error.is_some(),
        "self-signed accepted"
    );
    assert_eq!(restricted.results[0].status, None);

    let full = Runner::default()
        .run(&c, &opts(dir.path(), Trust::Full), |_| {})
        .await;
    assert_eq!(full.results[0].status, Some(200), "{:?}", full.results[0]);
}

#[tokio::test]
async fn restricted_skips_scripts_and_reports_it() {
    let server = ok_server().await;
    let mut r = Request::new("s", "GET", format!("{}/x", server.uri()));
    r.scripts.pre_request = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.collectionVariables.set('ran', '1');".into(),
    });
    r.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.test('t', () => pm.expect(1).to.equal(1));".into(),
    });
    let dir = project_dir();
    let c = collection(dir.path(), vec![r]);

    let (sum, rt) = Runner::default()
        .run_full(&c, &opts(dir.path(), Trust::Restricted), |_| {})
        .await;
    assert_eq!(sum.results[0].status, Some(200));
    assert!(sum.results[0].tests.is_empty());
    assert!(
        rt.warnings
            .iter()
            .any(|w| w == rigel_engine::SCRIPTS_SKIPPED)
    );
    assert!(sum.variables.local.get("ran").is_none());

    let (sum, rt) = Runner::default()
        .run_full(&c, &opts(dir.path(), Trust::Full), |_| {})
        .await;
    assert_eq!(sum.results[0].tests.len(), 1);
    assert!(rt.warnings.is_empty());
}

#[tokio::test]
async fn restricted_refuses_file_parts_and_binary_bodies() {
    let server = ok_server().await;
    let dir = project_dir();
    std::fs::write(dir.path().join("secret.txt"), "s3cret").unwrap();
    let mut a = Request::new("a", "POST", format!("{}/x", server.uri()));
    a.body = Body::Multipart {
        parts: vec![MultipartPart {
            key: "f".into(),
            value: String::new(),
            file: Some("secret.txt".into()),
            enabled: true,
            ..MultipartPart::text("", "")
        }],
    };
    let mut b = Request::new("b", "POST", format!("{}/x", server.uri()));
    b.body = Body::Binary {
        path: "secret.txt".into(),
        content_type: None,
    };
    let c = collection(dir.path(), vec![a, b]);

    let sum = Runner::default()
        .run(&c, &opts(dir.path(), Trust::Restricted), |_| {})
        .await;
    for r in &sum.results {
        let e = r.error.as_deref().unwrap_or_default();
        assert!(e.contains("workspace not trusted"), "{e}");
    }
    let sum = Runner::default()
        .run(&c, &opts(dir.path(), Trust::Full), |_| {})
        .await;
    assert!(sum.results.iter().all(|r| r.error.is_none()));
}

/// One client shared by several collections (the desktop app): a trusted collection's
/// `[network]` proxy applies to its own sends only, never to a later collection's.
#[tokio::test]
async fn a_trusted_collections_network_does_not_stick_to_the_shared_client() {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&api)
        .await;
    let (proxy_port, hits) = counting_proxy().await;
    let http = rigel_engine::HttpClient::default();
    let runner = Runner::new(http.clone(), Default::default());

    // Collection A: trusted, routes through its proxy.
    let a = project_dir();
    let mut coll_a = collection(a.path(), vec![Request::new("a", "GET", api.uri())]);
    coll_a.meta.network = Some(NetworkSettings {
        proxy: ProxySettings {
            mode: ProxyMode::Custom,
            url: format!("http://127.0.0.1:{proxy_port}"),
            ..ProxySettings::default()
        },
        ..NetworkSettings::default()
    });
    runner
        .run(&coll_a, &opts(a.path(), Trust::Full), |_| {})
        .await;
    assert!(hits.load(Ordering::SeqCst) > 0, "A used its own proxy");
    let after_a = hits.load(Ordering::SeqCst);

    // Collection B on the same client: no network block of its own, so it goes direct.
    let b = project_dir();
    let coll_b = collection(b.path(), vec![Request::new("b", "GET", api.uri())]);
    for trust in [Trust::Restricted, Trust::Full] {
        let s = runner.run(&coll_b, &opts(b.path(), trust), |_| {}).await;
        assert_eq!(s.results[0].status, Some(200), "{:?}", s.results[0].error);
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        after_a,
        "B went through A's proxy"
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
