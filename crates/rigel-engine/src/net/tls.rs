//! rustls client configuration: roots, mTLS identity, version floor, ALPN.

use std::path::Path;
use std::sync::Arc;

use rigel_model::{ClientCert, HttpVersion, NetworkSettings, TlsVersion};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerifier};
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::crypto::CryptoProvider;
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

use super::timing::TimingSessionStore;

/// Everything read from disk that goes into a TLS config.
pub(crate) struct TlsInputs {
    pub extra_roots: Vec<CertificateDer<'static>>,
    pub identity: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
}

/// Read CA bundles and the client identity (async, once per client build).
pub(crate) async fn load(
    net: &NetworkSettings,
    cert: Option<&ClientCert>,
    base_dir: &Path,
) -> Result<TlsInputs, String> {
    let mut extra_roots = Vec::new();
    for path in &net.tls.ca_bundles {
        let bytes = tokio::fs::read(super::resolve_path(base_dir, path))
            .await
            .map_err(|e| format!("cannot read CA bundle {path}: {e}"))?;
        let before = extra_roots.len();
        for c in CertificateDer::pem_slice_iter(&bytes) {
            extra_roots.push(c.map_err(|e| format!("invalid CA bundle {path}: {e}"))?);
        }
        if extra_roots.len() == before {
            return Err(format!("CA bundle {path} contains no certificates"));
        }
    }
    let identity = match cert {
        Some(c) => Some(load_identity(c, base_dir).await?),
        None => None,
    };
    Ok(TlsInputs {
        extra_roots,
        identity,
    })
}

async fn load_identity(
    c: &ClientCert,
    base_dir: &Path,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let cert_bytes = tokio::fs::read(super::resolve_path(base_dir, &c.cert_path))
        .await
        .map_err(|e| format!("cannot read client certificate {}: {e}", c.cert_path))?;
    match &c.key_path {
        Some(key_path) => {
            let key_bytes = tokio::fs::read(super::resolve_path(base_dir, key_path))
                .await
                .map_err(|e| format!("cannot read client key {key_path}: {e}"))?;
            let chain = CertificateDer::pem_slice_iter(&cert_bytes)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("invalid client certificate {}: {e}", c.cert_path))?;
            if chain.is_empty() {
                return Err(format!(
                    "client certificate {} contains no certificates",
                    c.cert_path
                ));
            }
            let key = PrivateKeyDer::from_pem_slice(&key_bytes)
                .map_err(|e| format!("invalid client key {key_path}: {e}"))?;
            Ok((chain, key))
        }
        None => {
            let pass = c.passphrase.clone().unwrap_or_default();
            tokio::task::spawn_blocking(move || pkcs12(&cert_bytes, &pass))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("invalid PKCS#12 bundle {}: {e}", c.cert_path))
        }
    }
}

fn pkcs12(
    data: &[u8],
    password: &str,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    use p12_keystore::{KeyStore, Pkcs12ImportPolicy};
    let store = KeyStore::from_pkcs12(data, password, Pkcs12ImportPolicy::Strict)
        .map_err(|e| e.to_string())?;
    let (_, chain) = store
        .private_key_chain()
        .ok_or("no private key found in bundle")?;
    let certs = chain
        .certs()
        .iter()
        .map(|c| CertificateDer::from(c.as_der().to_vec()))
        .collect();
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(chain.key().as_der().to_vec()));
    Ok((certs, key))
}

/// Build the rustls config for a client.
pub(crate) fn config(
    net: &NetworkSettings,
    verify: bool,
    inputs: TlsInputs,
) -> Result<ClientConfig, String> {
    // Explicit provider: never depend on (or be altered by) a process default.
    let provider: Arc<CryptoProvider> = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let versions: &[&rustls::SupportedProtocolVersion] = match net.tls.min_version {
        Some(TlsVersion::V1_3) => &[&rustls::version::TLS13],
        _ => rustls::DEFAULT_VERSIONS,
    };
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .map_err(|e| e.to_string())?;

    let builder = if !verify {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerifier(
                provider.signature_verification_algorithms,
            )))
    } else if net.tls.replace_system_roots {
        if inputs.extra_roots.is_empty() {
            return Err("replace_system_roots is set but no CA bundle was given".into());
        }
        let mut store = RootCertStore::empty();
        for c in inputs.extra_roots {
            store
                .add(c)
                .map_err(|e| format!("invalid CA certificate: {e}"))?;
        }
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider)
            .build()
            .map_err(|e| e.to_string())?;
        builder.with_webpki_verifier(verifier)
    } else {
        let verifier = if inputs.extra_roots.is_empty() {
            rustls_platform_verifier::Verifier::new(provider)
        } else {
            rustls_platform_verifier::Verifier::new_with_extra_roots(inputs.extra_roots, provider)
        }
        .map_err(|e| e.to_string())?;
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
    };

    let mut cfg = match inputs.identity {
        Some((chain, key)) => builder
            .with_client_auth_cert(chain, key)
            .map_err(|e| format!("invalid client certificate/key: {e}"))?,
        None => builder.with_no_client_auth(),
    };
    cfg.alpn_protocols = match net.http_version {
        HttpVersion::Auto => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
        HttpVersion::Http1 => vec![b"http/1.1".to_vec()],
        HttpVersion::Http2PriorKnowledge => vec![b"h2".to_vec()],
        HttpVersion::Http3 => vec![b"h3".to_vec()],
    };
    cfg.resumption = Resumption::store(Arc::new(TimingSessionStore::new()));
    Ok(cfg)
}

/// Accepts any server certificate (`verify_tls = false`).
#[derive(Debug)]
struct NoVerifier(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_ignores_process_default_provider() {
        let mut restricted = rustls::crypto::aws_lc_rs::default_provider();
        restricted.cipher_suites.truncate(1);
        let _ = restricted.install_default();
        let full = rustls::crypto::aws_lc_rs::default_provider()
            .cipher_suites
            .len();
        let cfg = config(
            &NetworkSettings::default(),
            false,
            TlsInputs {
                extra_roots: vec![],
                identity: None,
            },
        )
        .unwrap();
        assert_eq!(cfg.crypto_provider().cipher_suites.len(), full);
    }
}
