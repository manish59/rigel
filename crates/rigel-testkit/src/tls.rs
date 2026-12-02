//! Throw-away PKI for TLS tests: a CA, a CA-signed server certificate, a
//! self-signed server certificate, a CA-signed client certificate and one signed
//! by an unrelated CA. All PEM files are written to a temp directory.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use tokio_rustls::TlsAcceptor;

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

fn make_ca(cn: &str) -> Ca {
    let key = KeyPair::generate().expect("key");
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.distinguished_name.push(DnType::CommonName, cn);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key).expect("ca");
    Ca {
        der: cert.der().clone(),
        pem: cert.pem(),
        issuer: Issuer::new(params, key),
    }
}

fn leaf_params(cn: &str) -> CertificateParams {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
    params.distinguished_name.push(DnType::CommonName, cn);
    params.subject_alt_names = vec![
        SanType::DnsName("localhost".try_into().expect("san")),
        SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    ];
    params
}

fn to_leaf(cert: &rcgen::Certificate, key: &KeyPair) -> Leaf {
    Leaf {
        der: cert.der().clone(),
        key_der: key.serialize_der(),
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

fn signed_leaf(ca: &Ca, cn: &str) -> Leaf {
    let key = KeyPair::generate().expect("key");
    let cert = leaf_params(cn).signed_by(&key, &ca.issuer).expect("leaf");
    to_leaf(&cert, &key)
}

fn self_signed_leaf(cn: &str) -> Leaf {
    let key = KeyPair::generate().expect("key");
    let cert = leaf_params(cn).self_signed(&key).expect("leaf");
    to_leaf(&cert, &key)
}

fn config(
    leaf: &Leaf,
    client_ca: Option<&Ca>,
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> rustls::ServerConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .expect("versions");
    let builder = match client_ca {
        Some(ca) => {
            let mut roots = RootCertStore::empty();
            roots.add(ca.der.clone()).expect("root");
            builder.with_client_cert_verifier(
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                    .build()
                    .expect("verifier"),
            )
        }
        None => builder.with_no_client_auth(),
    };
    builder
        .with_single_cert(
            vec![leaf.der.clone()],
            PrivateKeyDer::from(PrivatePkcs8KeyDer::from(leaf.key_der.clone())),
        )
        .expect("cert")
}

/// The generated certificates and their files.
pub struct Pki {
    dir: tempfile::TempDir,
    ca: Ca,
    server: Leaf,
    self_signed: Leaf,
}

impl Pki {
    /// Generate everything and write the PEM files.
    pub fn new() -> Self {
        let ca = make_ca("Rigel Testkit CA");
        let other = make_ca("Unrelated CA");
        let server = signed_leaf(&ca, "localhost");
        let self_signed = self_signed_leaf("localhost");
        let client = signed_leaf(&ca, "rigel-client");
        let stranger = signed_leaf(&other, "stranger");
        let dir = tempfile::tempdir().expect("tempdir");
        let w = |n: &str, c: &str| std::fs::write(dir.path().join(n), c).expect("write pem");
        w("ca.pem", &ca.pem);
        w("server.pem", &server.cert_pem);
        w("server.key", &server.key_pem);
        w("selfsigned.pem", &self_signed.cert_pem);
        w("client.pem", &client.cert_pem);
        w("client.key", &client.key_pem);
        w("stranger.pem", &stranger.cert_pem);
        w("stranger.key", &stranger.key_pem);
        w("other-ca.pem", &other.pem);
        Self {
            dir,
            ca,
            server,
            self_signed,
        }
    }

    /// Directory with the PEM files.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }
    /// Absolute path of a generated file: `ca.pem`, `server.pem`, `client.pem`,
    /// `client.key`, `selfsigned.pem`, `stranger.pem`, `stranger.key`, `other-ca.pem`.
    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// TLS 1.2 + 1.3, CA-signed certificate, no client auth.
    pub fn acceptor(&self) -> TlsAcceptor {
        TlsAcceptor::from(Arc::new(config(&self.server, None, rustls::ALL_VERSIONS)))
    }
    /// TLS 1.2 + 1.3, self-signed certificate (not trusted by anything).
    pub fn acceptor_self_signed(&self) -> TlsAcceptor {
        TlsAcceptor::from(Arc::new(config(
            &self.self_signed,
            None,
            rustls::ALL_VERSIONS,
        )))
    }
    /// Requires a client certificate signed by this CA.
    pub fn acceptor_mtls(&self) -> TlsAcceptor {
        TlsAcceptor::from(Arc::new(config(
            &self.server,
            Some(&self.ca),
            rustls::ALL_VERSIONS,
        )))
    }
    /// TLS 1.2 only (to test a TLS 1.3 minimum).
    pub fn acceptor_tls12_only(&self) -> TlsAcceptor {
        TlsAcceptor::from(Arc::new(config(
            &self.server,
            None,
            &[&rustls::version::TLS12],
        )))
    }
}

impl Default for Pki {
    fn default() -> Self {
        Self::new()
    }
}
