//! TLS / mTLS / `--insecure` against an in-process tonic server (reflection
//! service) using certificates generated with rcgen at test time.

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
};
use rigel_grpc::{ConnectOptions, Schema, connect};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Identity, ServerTlsConfig};

struct Ca {
    pem: String,
    issuer: Issuer<'static, KeyPair>,
}

struct Leaf {
    cert_pem: String,
    key_pem: String,
}

fn new_ca(name: &str) -> Ca {
    let key = KeyPair::generate().unwrap();
    let mut p = CertificateParams::new(vec![]).unwrap();
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.distinguished_name.push(DnType::CommonName, name);
    let cert = p.self_signed(&key).unwrap();
    Ca {
        pem: cert.pem(),
        issuer: Issuer::new(p, key),
    }
}

fn leaf(ca: &Ca, san: &str, client: bool) -> Leaf {
    let key = KeyPair::generate().unwrap();
    let mut p = CertificateParams::new(vec![san.to_string()]).unwrap();
    p.extended_key_usages = vec![if client {
        ExtendedKeyUsagePurpose::ClientAuth
    } else {
        ExtendedKeyUsagePurpose::ServerAuth
    }];
    let cert = p.signed_by(&key, &ca.issuer).unwrap();
    Leaf {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

/// Start a TLS reflection server; returns its `https://` address.
async fn serve(server: &Leaf, client_ca: Option<&Ca>) -> String {
    rigel_grpc::ensure_crypto_provider();
    let mut compiler = protox::Compiler::new(["."]).unwrap();
    compiler.include_imports(true);
    let reflection = tonic_reflection::server::Builder::configure()
        .register_encoded_file_descriptor_set(&compiler.encode_file_descriptor_set())
        .build_v1()
        .unwrap();
    let mut tls =
        ServerTlsConfig::new().identity(Identity::from_pem(&server.cert_pem, &server.key_pem));
    if let Some(ca) = client_ca {
        tls = tls.client_ca_root(tonic::transport::Certificate::from_pem(ca.pem.clone()));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tonic::transport::Server::builder()
        .tls_config(tls)
        .unwrap()
        .add_service(reflection)
        .serve_with_incoming(TcpListenerStream::new(listener));
    tokio::spawn(server);
    format!("https://127.0.0.1:{}", addr.port())
}

/// Connect and perform a real RPC (reflection); returns the error text on failure.
async fn try_rpc(addr: &str, opts: &ConnectOptions) -> Result<(), String> {
    // With TLS 1.3 a rejected client certificate surfaces on the first RPC.
    let ch = connect(addr, opts).await.map_err(|e| e.to_string())?;
    Schema::from_reflection(&ch)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn opts(ca: Option<&Ca>, client: Option<&Leaf>) -> ConnectOptions {
    ConnectOptions {
        ca_pem: ca.map(|c| c.pem.clone().into_bytes()),
        client_cert_pem: client.map(|c| c.cert_pem.clone().into_bytes()),
        client_key_pem: client.map(|c| c.key_pem.clone().into_bytes()),
        domain: Some("localhost".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn tls_with_trusted_ca_succeeds() {
    let ca = new_ca("test ca");
    let addr = serve(&leaf(&ca, "localhost", false), None).await;
    try_rpc(&addr, &opts(Some(&ca), None)).await.unwrap();
}

#[tokio::test]
async fn tls_without_ca_or_with_wrong_ca_fails_clearly() {
    let ca = new_ca("test ca");
    let other = new_ca("other ca");
    let addr = serve(&leaf(&ca, "localhost", false), None).await;

    for o in [opts(None, None), opts(Some(&other), None)] {
        let err = try_rpc(&addr, &o).await.unwrap_err();
        assert!(
            err.to_lowercase().contains("certificate") || err.contains("UnknownIssuer"),
            "unclear error: {err}"
        );
    }
}

#[tokio::test]
async fn tls_wrong_server_name_fails() {
    let ca = new_ca("test ca");
    let addr = serve(&leaf(&ca, "localhost", false), None).await;
    let mut o = opts(Some(&ca), None);
    o.domain = Some("not-the-host.example".into());
    assert!(try_rpc(&addr, &o).await.is_err());
}

#[tokio::test]
async fn insecure_skips_verification() {
    let ca = new_ca("test ca");
    let addr = serve(&leaf(&ca, "localhost", false), None).await;
    let mut o = opts(None, None);
    o.insecure = true;
    try_rpc(&addr, &o).await.unwrap();
    // Even a mismatched server name is accepted.
    o.domain = Some("whatever.example".into());
    try_rpc(&addr, &o).await.unwrap();
}

#[tokio::test]
async fn mtls_requires_valid_client_cert() {
    let ca = new_ca("test ca");
    let other = new_ca("other ca");
    let addr = serve(&leaf(&ca, "localhost", false), Some(&ca)).await;

    let good = leaf(&ca, "client", true);
    try_rpc(&addr, &opts(Some(&ca), Some(&good))).await.unwrap();

    // No client certificate.
    let err = try_rpc(&addr, &opts(Some(&ca), None)).await.unwrap_err();
    assert!(!err.is_empty());

    // Client certificate from an untrusted CA.
    let bad = leaf(&other, "client", true);
    assert!(try_rpc(&addr, &opts(Some(&ca), Some(&bad))).await.is_err());

    // Insecure still must present a client cert when the server demands one.
    let mut o = opts(None, Some(&good));
    o.insecure = true;
    try_rpc(&addr, &o).await.unwrap();
    o.client_cert_pem = None;
    o.client_key_pem = None;
    assert!(try_rpc(&addr, &o).await.is_err());
}

#[tokio::test]
async fn cert_without_key_is_rejected() {
    let ca = new_ca("test ca");
    let good = leaf(&ca, "client", true);
    let mut o = opts(Some(&ca), Some(&good));
    o.client_key_pem = None;
    let err = connect("https://127.0.0.1:1", &o).await.unwrap_err();
    assert!(err.to_string().contains("together"));
}
