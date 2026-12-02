use std::time::Duration;

use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};

use crate::GrpcError;

/// Connection settings.
#[derive(Debug, Clone, Default)]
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
    /// TCP connect timeout.
    pub connect_timeout: Option<Duration>,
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
        let mut cfg = ClientTlsConfig::new()
            .with_native_roots()
            .with_webpki_roots();
        if let Some(ca) = &opts.ca_pem {
            cfg = cfg.ca_certificate(Certificate::from_pem(ca));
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
        ep = ep
            .tls_config(cfg)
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
