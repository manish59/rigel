use std::sync::Arc;
use std::time::Duration;

use rustls::DigitallySignedStruct;
use rustls::SignatureScheme;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};

use crate::GrpcError;

/// Connection settings.
#[derive(Clone, Default)]
pub struct ConnectOptions {
    /// Force plaintext h2c for a bare `host:port` address (`http://` implies it).
    pub plaintext: bool,
    /// PEM-encoded custom CA certificate(s).
    pub ca_pem: Option<Vec<u8>>,
    /// PEM client certificate for mTLS (needs `client_key_pem`).
    pub client_cert_pem: Option<Vec<u8>>,
    /// PEM client private key for mTLS.
    pub client_key_pem: Option<Vec<u8>>,
    /// Override the TLS server name.
    pub domain: Option<String>,
    /// Skip server certificate verification (dangerous; TLS only).
    pub insecure: bool,
    /// TCP connect timeout.
    pub connect_timeout: Option<Duration>,
}

impl std::fmt::Debug for ConnectOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("plaintext", &self.plaintext)
            .field("ca_pem", &self.ca_pem.as_ref().map(Vec::len))
            .field(
                "client_cert_pem",
                &self.client_cert_pem.as_ref().map(Vec::len),
            )
            .field(
                "client_key_pem",
                &self.client_key_pem.as_ref().map(|_| "<redacted>"),
            )
            .field("domain", &self.domain)
            .field("insecure", &self.insecure)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

/// Open a channel to `addr` (`host:port`, `http://…` or `https://…`).
pub async fn connect(addr: &str, opts: &ConnectOptions) -> Result<Channel, GrpcError> {
    let (uri, tls) = if addr.starts_with("http://") {
        (addr.to_string(), false)
    } else if addr.starts_with("https://") {
        (addr.to_string(), true)
    } else if opts.plaintext {
        (format!("http://{addr}"), false)
    } else {
        (format!("https://{addr}"), true)
    };
    let mut ep = Endpoint::from_shared(uri).map_err(|e| GrpcError::Connect(e.to_string()))?;
    if let Some(t) = opts.connect_timeout {
        ep = ep.connect_timeout(t);
    }
    if tls {
        ensure_crypto_provider();
        let mut cfg = ClientTlsConfig::new();
        if !opts.insecure {
            cfg = cfg.with_native_roots().with_webpki_roots();
            if let Some(ca) = &opts.ca_pem {
                cfg = cfg.ca_certificate(Certificate::from_pem(ca));
            }
        }
        match (&opts.client_cert_pem, &opts.client_key_pem) {
            (Some(c), Some(k)) => cfg = cfg.identity(Identity::from_pem(c, k)),
            (None, None) => {}
            _ => {
                return Err(GrpcError::Connect(
                    "client certificate and key must be given together".into(),
                ));
            }
        }
        if let Some(d) = &opts.domain {
            cfg = cfg.domain_name(d.clone());
        }
        ep = if opts.insecure {
            ep.tls_config_with_verifier(cfg, Arc::new(NoVerify::new()))
        } else {
            ep.tls_config(cfg)
        }
        .map_err(|e| GrpcError::Connect(e.to_string()))?;
    }
    ep.connect().await.map_err(|e| {
        let mut msg = e.to_string();
        let mut src = std::error::Error::source(&e);
        while let Some(s) = src {
            msg.push_str(": ");
            msg.push_str(&s.to_string());
            src = s.source();
        }
        GrpcError::Connect(msg)
    })
}

/// Accepts any server certificate (used for `--insecure`).
#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);

impl NoVerify {
    fn new() -> Self {
        Self(Arc::new(aws_lc_rs::default_provider()))
    }
}

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Install the `aws-lc-rs` rustls provider as the process default if none is
/// set. The workspace links both `ring` and `aws-lc-rs`, so tonic cannot pick
/// one from crate features; `aws-lc-rs` matches the HTTP engine and keeps the
/// post-quantum hybrid key exchange.
pub fn ensure_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}
