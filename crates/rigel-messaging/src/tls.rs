//! TLS settings shared by the three clients. Config is built with
//! `ClientConfig::builder_with_provider` and the aws-lc-rs provider, never `builder()`.

use std::path::PathBuf;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use serde::{Deserialize, Serialize};

use crate::{MessagingError, Result};

/// TLS settings as the user states them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlsOptions {
    /// Use TLS.
    #[serde(default)]
    pub enabled: bool,
    /// Extra trusted CA bundle (PEM file), added to the OS roots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<PathBuf>,
    /// Client certificate chain (PEM file) for mTLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert: Option<PathBuf>,
    /// Client private key (PEM file) for mTLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key: Option<PathBuf>,
    /// Do not verify the server certificate (insecure).
    #[serde(default)]
    pub insecure: bool,
}

/// PEM material read from disk.
#[derive(Clone, Default)]
pub struct TlsMaterial {
    /// Extra CA certificates (PEM).
    pub ca_pem: Option<Vec<u8>>,
    /// Client certificate chain (PEM).
    pub cert_pem: Option<Vec<u8>>,
    /// Client private key (PEM).
    pub key_pem: Option<Vec<u8>>,
    /// Skip server verification.
    pub insecure: bool,
}

impl std::fmt::Debug for TlsMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsMaterial")
            .field("ca_pem", &self.ca_pem.as_ref().map(Vec::len))
            .field("cert_pem", &self.cert_pem.as_ref().map(Vec::len))
            .field("key_pem", &crate::secret(&self.key_pem))
            .field("insecure", &self.insecure)
            .finish()
    }
}

async fn read(path: &PathBuf) -> Result<Vec<u8>> {
    tokio::fs::read(path)
        .await
        .map_err(|source| MessagingError::Io {
            path: path.display().to_string(),
            source,
        })
}

impl TlsOptions {
    /// Read the referenced PEM files (async, so the runtime is not blocked).
    pub async fn load(&self) -> Result<TlsMaterial> {
        if self.client_cert.is_some() != self.client_key.is_some() {
            return Err(MessagingError::Config(
                "mTLS needs both a client certificate and a client key".into(),
            ));
        }
        let ca_pem = match &self.ca_file {
            Some(p) => Some(read(p).await?),
            None => None,
        };
        let cert_pem = match &self.client_cert {
            Some(p) => Some(read(p).await?),
            None => None,
        };
        let key_pem = match &self.client_key {
            Some(p) => Some(read(p).await?),
            None => None,
        };
        Ok(TlsMaterial {
            ca_pem,
            cert_pem,
            key_pem,
            insecure: self.insecure,
        })
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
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
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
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

fn certs(pem: &[u8], what: &str) -> Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_slice_iter(pem)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| MessagingError::Config(format!("invalid {what} PEM: {e}")))
}

impl TlsMaterial {
    /// Build a rustls client config: OS roots + extra CA (or no verification), optional mTLS.
    pub fn client_config(&self) -> Result<ClientConfig> {
        let cfg_err = |e: rustls::Error| MessagingError::Config(format!("tls config: {e}"));
        let p = provider();
        let builder = ClientConfig::builder_with_provider(p.clone())
            .with_safe_default_protocol_versions()
            .map_err(cfg_err)?;
        let wants_auth = if self.insecure {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoVerify(p)))
        } else {
            let mut roots = RootCertStore::empty();
            let native = rustls_native_certs::load_native_certs();
            roots.add_parsable_certificates(native.certs);
            if let Some(ca) = &self.ca_pem {
                let extra = certs(ca, "CA")?;
                if extra.is_empty() {
                    return Err(MessagingError::Config("CA file has no certificates".into()));
                }
                roots.add_parsable_certificates(extra);
            }
            builder.with_root_certificates(roots)
        };
        match (&self.cert_pem, &self.key_pem) {
            (Some(c), Some(k)) => {
                let chain = certs(c, "client certificate")?;
                if chain.is_empty() {
                    return Err(MessagingError::Config(
                        "client certificate file has no certificates".into(),
                    ));
                }
                let key = PrivateKeyDer::from_pem_slice(k)
                    .map_err(|e| MessagingError::Config(format!("invalid client key PEM: {e}")))?;
                wants_auth
                    .with_client_auth_cert(chain, key)
                    .map_err(cfg_err)
            }
            _ => Ok(wants_auth.with_no_client_auth()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insecure_config_builds_without_files() {
        let m = TlsMaterial {
            insecure: true,
            ..Default::default()
        };
        m.client_config().unwrap();
    }

    #[test]
    fn bad_ca_pem_is_an_error() {
        let m = TlsMaterial {
            ca_pem: Some(b"-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----\n".to_vec()),
            ..Default::default()
        };
        assert!(m.client_config().is_err());
        let empty = TlsMaterial {
            ca_pem: Some(b"nothing".to_vec()),
            ..Default::default()
        };
        assert!(empty.client_config().is_err());
    }

    #[tokio::test]
    async fn half_mtls_is_rejected() {
        let o = TlsOptions {
            enabled: true,
            client_cert: Some("c.pem".into()),
            ..Default::default()
        };
        assert!(o.load().await.is_err());
    }

    #[test]
    fn debug_hides_key() {
        let m = TlsMaterial {
            key_pem: Some(b"SECRET".to_vec()),
            ..Default::default()
        };
        assert!(!format!("{m:?}").contains("SECRET"));
    }
}
