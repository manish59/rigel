//! TLS inspection: certificate chain, negotiated parameters and trust verdict.
//!
//! The probe completes the handshake even when the certificate is not
//! trusted, so the chain can be reported. The trust verdict is the real one:
//! the capturing verifier asks the normal platform verifier (system roots
//! plus any extra CA given) and records its answer without altering it.

use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use x509_parser::prelude::*;
use x509_parser::public_key::PublicKey;

/// One certificate of the served chain.
#[derive(Debug, Clone, Serialize)]
pub struct CertInfo {
    /// Subject distinguished name.
    pub subject: String,
    /// Issuer distinguished name.
    pub issuer: String,
    /// Serial number (hex).
    pub serial: String,
    /// Subject alternative names (DNS names and IPs).
    pub sans: Vec<String>,
    /// Start of validity, RFC 3339 UTC.
    pub not_before: String,
    /// End of validity, RFC 3339 UTC.
    pub not_after: String,
    /// Whole days until expiry (negative once expired).
    pub days_left: i64,
    /// `RSA 2048`, `EC P-256`, `Ed25519`, ...
    pub key_type: String,
    /// Signature algorithm name, e.g. `sha256WithRSAEncryption`.
    pub signature_algorithm: String,
    /// True for CA certificates.
    pub is_ca: bool,
    /// True when subject equals issuer.
    pub self_signed: bool,
    /// SHA-256 fingerprint (hex).
    pub sha256: String,
}

/// Result of a TLS inspection.
#[derive(Debug, Clone, Serialize)]
pub struct TlsResult {
    /// Host connected to.
    pub host: String,
    /// Port connected to.
    pub port: u16,
    /// SNI sent.
    pub sni: String,
    /// `TLSv1.3` or `TLSv1.2`.
    pub protocol: String,
    /// Negotiated cipher suite.
    pub cipher: String,
    /// Negotiated ALPN protocol, if any.
    pub alpn: Option<String>,
    /// True when the chain validates against the system roots (plus any extra CA).
    pub trusted: bool,
    /// True when the leaf certificate covers the host name.
    pub hostname_match: bool,
    /// Why validation failed, when it did.
    pub verify_error: Option<String>,
    /// True when the server stapled an OCSP response.
    pub ocsp_stapled: bool,
    /// Whole days until the leaf expires (negative once expired).
    pub days_left: i64,
    /// Chain as served, leaf first.
    pub chain: Vec<CertInfo>,
    /// TCP connect time in milliseconds.
    pub connect_ms: f64,
    /// TLS handshake time in milliseconds.
    pub handshake_ms: f64,
}

/// Options for [`tls`].
#[derive(Debug, Clone, Default)]
pub struct TlsOptions {
    /// Server name to send and validate (default: the host).
    pub sni: Option<String>,
    /// Connect and handshake timeout (default 10 s).
    pub timeout: Option<Duration>,
    /// Extra trusted CA certificates (DER), in addition to the system roots.
    pub extra_roots: Vec<Vec<u8>>,
}

#[derive(Default)]
struct Captured {
    chain: Vec<CertificateDer<'static>>,
    ocsp: Vec<u8>,
    verdict: Option<Result<(), rustls::Error>>,
}

#[derive(Debug)]
struct Capturing {
    inner: Arc<dyn ServerCertVerifier>,
    state: Arc<Mutex<Captured>>,
}

impl std::fmt::Debug for Captured {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Captured")
    }
}

impl ServerCertVerifier for Capturing {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let real = self
            .inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now);
        if let Ok(mut s) = self.state.lock() {
            s.chain = std::iter::once(end_entity)
                .chain(intermediates)
                .map(|c| c.clone().into_owned())
                .collect();
            s.ocsp = ocsp.to_vec();
            s.verdict = Some(real.as_ref().map(|_| ()).map_err(Clone::clone));
        }
        // Inspection mode: finish the handshake so parameters can be read.
        // The genuine verdict is recorded above and reported as `trusted`.
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// RFC 3339 UTC timestamp for a unix time.
pub fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Whole days from `now` until `not_after` (floor; negative once past).
pub fn days_until(not_after: i64, now: i64) -> i64 {
    (not_after - now).div_euclid(86_400)
}

fn sig_name(oid: &str) -> String {
    match oid {
        "1.2.840.113549.1.1.5" => "sha1WithRSAEncryption",
        "1.2.840.113549.1.1.11" => "sha256WithRSAEncryption",
        "1.2.840.113549.1.1.12" => "sha384WithRSAEncryption",
        "1.2.840.113549.1.1.13" => "sha512WithRSAEncryption",
        "1.2.840.113549.1.1.10" => "rsassaPss",
        "1.2.840.10045.4.1" => "ecdsa-with-SHA1",
        "1.2.840.10045.4.3.2" => "ecdsa-with-SHA256",
        "1.2.840.10045.4.3.3" => "ecdsa-with-SHA384",
        "1.2.840.10045.4.3.4" => "ecdsa-with-SHA512",
        "1.3.101.112" => "Ed25519",
        "1.3.101.113" => "Ed448",
        other => return other.to_owned(),
    }
    .to_owned()
}

fn key_type(cert: &X509Certificate<'_>) -> String {
    let spki = cert.public_key();
    let oid = spki.algorithm.algorithm.to_id_string();
    match oid.as_str() {
        "1.3.101.112" => return "Ed25519".into(),
        "1.3.101.113" => return "Ed448".into(),
        _ => {}
    }
    match spki.parsed() {
        Ok(PublicKey::RSA(r)) => format!("RSA {}", r.key_size()),
        Ok(PublicKey::EC(p)) => match p.key_size() {
            256 => "EC P-256".into(),
            384 => "EC P-384".into(),
            521 => "EC P-521".into(),
            n => format!("EC {n}"),
        },
        Ok(PublicKey::DSA(_)) => "DSA".into(),
        _ => oid,
    }
}

fn san_list(cert: &X509Certificate<'_>) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(Some(ext)) = cert.subject_alternative_name() {
        for n in &ext.value.general_names {
            match n {
                GeneralName::DNSName(d) => out.push((*d).to_owned()),
                GeneralName::IPAddress(b) => match b.len() {
                    4 => out.push(IpAddr::from([b[0], b[1], b[2], b[3]]).to_string()),
                    16 => {
                        let mut a = [0u8; 16];
                        a.copy_from_slice(b);
                        out.push(IpAddr::from(a).to_string());
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
    out
}

/// Describe one DER certificate; `now` is unix seconds.
pub fn cert_info(der: &[u8], now: i64) -> Result<CertInfo, String> {
    let (_, cert) = X509Certificate::from_der(der).map_err(|e| format!("bad certificate: {e}"))?;
    let nb = cert.validity().not_before.timestamp();
    let na = cert.validity().not_after.timestamp();
    Ok(CertInfo {
        subject: cert.subject().to_string(),
        issuer: cert.issuer().to_string(),
        serial: cert.raw_serial_as_string(),
        sans: san_list(&cert),
        not_before: rfc3339(nb),
        not_after: rfc3339(na),
        days_left: days_until(na, now),
        key_type: key_type(&cert),
        signature_algorithm: sig_name(&cert.signature_algorithm.algorithm.to_id_string()),
        is_ca: cert.is_ca(),
        self_signed: cert.subject().as_raw() == cert.issuer().as_raw(),
        sha256: hex::encode(Sha256::digest(der)),
    })
}

/// Does `pattern` (possibly `*.example.com`) cover `host`?
fn name_matches(pattern: &str, host: &str) -> bool {
    let (p, h) = (pattern.to_ascii_lowercase(), host.to_ascii_lowercase());
    match p.strip_prefix("*.") {
        Some(rest) => h
            .split_once('.')
            .is_some_and(|(label, tail)| !label.is_empty() && tail == rest),
        None => p == h,
    }
}

fn covers_host(info: &CertInfo, host: &str) -> bool {
    info.sans.iter().any(|s| name_matches(s, host))
}

fn config(extra_roots: &[Vec<u8>], state: Arc<Mutex<Captured>>) -> Result<ClientConfig, String> {
    let provider: Arc<CryptoProvider> = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let inner: Arc<dyn ServerCertVerifier> = if extra_roots.is_empty() {
        Arc::new(
            rustls_platform_verifier::Verifier::new(provider.clone()).map_err(|e| e.to_string())?,
        )
    } else {
        let roots: Vec<CertificateDer<'static>> = extra_roots
            .iter()
            .map(|d| CertificateDer::from(d.clone()))
            .collect();
        Arc::new(
            rustls_platform_verifier::Verifier::new_with_extra_roots(roots, provider.clone())
                .map_err(|e| e.to_string())?,
        )
    };
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Capturing { inner, state }))
        .with_no_client_auth();
    let mut cfg = cfg;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(cfg)
}

/// DER bodies of every certificate in a PEM bundle.
pub fn pem_certificates(pem: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    use rustls::pki_types::pem::PemObject;
    CertificateDer::pem_slice_iter(pem)
        .map(|c| {
            c.map(|c| c.to_vec())
                .map_err(|e| format!("invalid PEM: {e}"))
        })
        .collect()
}

/// Connect to `host:port`, handshake and describe what the server presented.
pub async fn tls(host: &str, port: u16, opts: &TlsOptions) -> Result<TlsResult, String> {
    let timeout = opts.timeout.unwrap_or(Duration::from_secs(10));
    let sni = opts.sni.clone().unwrap_or_else(|| host.to_owned());
    let server_name = ServerName::try_from(sni.clone())
        .map_err(|e| format!("invalid server name {sni:?}: {e}"))?;
    let state = Arc::new(Mutex::new(Captured::default()));
    let connector = TlsConnector::from(Arc::new(config(&opts.extra_roots, state.clone())?));

    let t0 = Instant::now();
    let tcp = tokio::time::timeout(timeout, TcpStream::connect((host, port)))
        .await
        .map_err(|_| format!("connect to {host}:{port} timed out"))?
        .map_err(|e| format!("connect to {host}:{port}: {e}"))?;
    let connect_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let t1 = Instant::now();
    let stream = tokio::time::timeout(timeout, connector.connect(server_name, tcp))
        .await
        .map_err(|_| format!("TLS handshake with {host}:{port} timed out"))?
        .map_err(|e| format!("TLS handshake with {host}:{port} failed: {e}"))?;
    let handshake_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let (_, conn) = stream.get_ref();
    let protocol = conn
        .protocol_version()
        .map(|v| match v {
            rustls::ProtocolVersion::TLSv1_3 => "TLSv1.3".to_owned(),
            rustls::ProtocolVersion::TLSv1_2 => "TLSv1.2".to_owned(),
            other => format!("{other:?}"),
        })
        .unwrap_or_default();
    let cipher = conn
        .negotiated_cipher_suite()
        .map(|c| format!("{:?}", c.suite()))
        .unwrap_or_default();
    let alpn = conn
        .alpn_protocol()
        .map(|p| String::from_utf8_lossy(p).into_owned());

    let (chain_der, ocsp, verdict) = {
        let s = state.lock().map_err(|_| "internal error".to_owned())?;
        (s.chain.clone(), !s.ocsp.is_empty(), s.verdict.clone())
    };
    let now = now_unix();
    let chain: Vec<CertInfo> = chain_der
        .iter()
        .map(|d| cert_info(d, now))
        .collect::<Result<_, _>>()?;
    let leaf = chain.first().ok_or("server presented no certificate")?;
    let name_for_match = sni.trim_matches(['[', ']']).to_owned();
    let (trusted, verify_error) = match verdict {
        Some(Ok(())) => (true, None),
        Some(Err(e)) => (false, Some(e.to_string())),
        None => (false, Some("certificate was not verified".into())),
    };
    Ok(TlsResult {
        host: host.to_owned(),
        port,
        sni,
        protocol,
        cipher,
        alpn,
        trusted,
        hostname_match: covers_host(leaf, &name_for_match),
        verify_error,
        ocsp_stapled: ocsp,
        days_left: leaf.days_left,
        chain,
        connect_ms,
        handshake_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_math() {
        let now = 1_000_000;
        assert_eq!(days_until(now + 86_400 * 14 + 5, now), 14);
        assert_eq!(days_until(now + 86_399, now), 0);
        assert_eq!(days_until(now - 1, now), -1);
        assert_eq!(days_until(now - 86_400 * 3, now), -3);
    }

    #[test]
    fn rfc3339_formats() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_709_210_096), "2024-02-29T12:34:56Z");
    }

    #[test]
    fn wildcard_matching() {
        assert!(name_matches("*.example.com", "api.example.com"));
        assert!(!name_matches("*.example.com", "example.com"));
        assert!(!name_matches("*.example.com", "a.b.example.com"));
        assert!(name_matches("Example.com", "example.COM"));
    }
}
