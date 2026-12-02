//! App-wide network preferences (proxy, CA bundles, client certificates, TLS,
//! default timeout, redirects). Persisted as `network.toml` in the app config
//! dir and applied to every send: the network part goes to the shared
//! `HttpClient`, the rest is merged into the request before it is sent.
//! Per-request and per-collection settings still override these.

use std::path::Path;
use std::sync::RwLock;

use rigel_model::{
    ClientCert, NetworkSettings, ProxyMode, ProxySettings, Request, TlsSettings, TlsVersion,
};
use serde::{Deserialize, Serialize};

/// One client certificate entry (no passphrase is stored here: protected
/// keys are configured on the request).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertPref {
    /// Host pattern (`api.example.com`, `*.example.com`, `*`).
    pub host: String,
    /// PEM certificate chain, or a PKCS#12 bundle when `key_path` is empty.
    pub cert_path: String,
    /// PEM private key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_path: Option<String>,
}

/// The persisted network preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetPrefs {
    /// Where the proxy comes from.
    pub proxy_mode: ProxyMode,
    /// Custom proxy URL.
    pub proxy_url: String,
    /// Hosts that bypass the proxy.
    pub no_proxy: String,
    /// PEM files with extra CA certificates.
    pub ca_bundles: Vec<String>,
    /// Trust only the CA bundles.
    pub replace_system_roots: bool,
    /// Lowest accepted TLS version.
    pub min_tls: Option<TlsVersion>,
    /// Client certificates (mTLS).
    pub client_certs: Vec<CertPref>,
    /// Verify server certificates (turning this off is unsafe).
    pub verify_tls: bool,
    /// Timeout for requests that set none, in ms; `None` means no limit.
    pub timeout_ms: Option<u64>,
    /// Follow redirects for requests that keep the default.
    pub follow_redirects: bool,
}

impl Default for NetPrefs {
    fn default() -> Self {
        Self {
            proxy_mode: ProxyMode::System,
            proxy_url: String::new(),
            no_proxy: String::new(),
            ca_bundles: Vec::new(),
            replace_system_roots: false,
            min_tls: None,
            client_certs: Vec::new(),
            verify_tls: true,
            timeout_ms: None,
            follow_redirects: true,
        }
    }
}

/// Proxy URL schemes the engine understands.
const PROXY_SCHEMES: [&str; 4] = ["http://", "https://", "socks5://", "socks5h://"];

/// Check a custom proxy URL; empty is allowed (the mode decides).
pub fn validate_proxy_url(url: &str) -> Result<(), String> {
    let u = url.trim();
    if u.is_empty() {
        return Ok(());
    }
    if !PROXY_SCHEMES.iter().any(|s| u.starts_with(s)) {
        return Err("Start with http://, https://, socks5:// or socks5h://".into());
    }
    match url::Url::parse(u) {
        Ok(p) if p.host_str().is_some() => Ok(()),
        _ => Err("Not a valid proxy URL".into()),
    }
}

impl NetPrefs {
    /// Load from `path`; a missing or broken file gives the defaults.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Save to `path` (best effort).
    pub fn save(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(t) = toml::to_string_pretty(self) {
            let _ = std::fs::write(path, t);
        }
    }

    /// The engine-level network settings.
    pub fn to_network(&self) -> NetworkSettings {
        NetworkSettings {
            proxy: ProxySettings {
                mode: self.proxy_mode,
                url: if self.proxy_mode == ProxyMode::Custom {
                    self.proxy_url.trim().to_owned()
                } else {
                    String::new()
                },
                username: None,
                password: None,
                no_proxy: self.no_proxy.trim().to_owned(),
            },
            tls: TlsSettings {
                ca_bundles: self
                    .ca_bundles
                    .iter()
                    .filter(|p| !p.trim().is_empty())
                    .cloned()
                    .collect(),
                replace_system_roots: self.replace_system_roots,
                min_version: self.min_tls,
                client_certs: self
                    .client_certs
                    .iter()
                    .filter(|c| !c.host.trim().is_empty() && !c.cert_path.trim().is_empty())
                    .map(|c| ClientCert {
                        host: c.host.trim().to_owned(),
                        cert_path: c.cert_path.clone(),
                        key_path: c.key_path.clone().filter(|k| !k.is_empty()),
                        passphrase: None,
                    })
                    .collect(),
            },
            ..NetworkSettings::default()
        }
    }

    /// Merge the app defaults into a request about to be sent. Anything the
    /// request sets itself wins: the timeout only fills a blank, and a
    /// request that keeps the default (follow redirects, verify TLS) takes
    /// the app-wide choice.
    pub fn apply_to_request(&self, req: &mut Request) {
        if req.settings.timeout_ms.is_none() {
            req.settings.timeout_ms = self.timeout_ms;
        }
        if !self.follow_redirects {
            req.settings.follow_redirects = false;
        }
        if !self.verify_tls {
            req.settings.verify_tls = false;
        }
    }
}

fn current_cell() -> &'static RwLock<NetPrefs> {
    static CELL: std::sync::OnceLock<RwLock<NetPrefs>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| RwLock::new(NetPrefs::default()))
}

/// The preferences in force (read by every send).
pub fn current() -> NetPrefs {
    current_cell().read().map(|g| g.clone()).unwrap_or_default()
}

/// Replace the preferences in force.
pub fn set_current(p: NetPrefs) {
    if let Ok(mut g) = current_cell().write() {
        *g = p;
    }
}

/// Where the preferences live.
pub fn path() -> std::path::PathBuf {
    crate::model::config_dir().join("network.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_change_nothing() {
        let p = NetPrefs::default();
        let mut r = Request::new("t", "GET", "http://x");
        let before = r.clone();
        p.apply_to_request(&mut r);
        assert_eq!(r, before);
        assert!(p.to_network().is_default());
    }

    #[test]
    fn timeout_fills_only_a_blank() {
        let p = NetPrefs {
            timeout_ms: Some(5000),
            follow_redirects: false,
            verify_tls: false,
            ..NetPrefs::default()
        };
        let mut r = Request::new("t", "GET", "http://x");
        p.apply_to_request(&mut r);
        assert_eq!(r.settings.timeout_ms, Some(5000));
        assert!(!r.settings.follow_redirects && !r.settings.verify_tls);
        let mut own = Request::new("t", "GET", "http://x");
        own.settings.timeout_ms = Some(100);
        p.apply_to_request(&mut own);
        assert_eq!(own.settings.timeout_ms, Some(100));
    }

    #[test]
    fn network_conversion() {
        let p = NetPrefs {
            proxy_mode: ProxyMode::Custom,
            proxy_url: " http://proxy.local:8080 ".into(),
            no_proxy: "localhost,.corp".into(),
            ca_bundles: vec!["/etc/ca.pem".into(), "  ".into()],
            min_tls: Some(TlsVersion::V1_3),
            client_certs: vec![
                CertPref {
                    host: "*.example.com".into(),
                    cert_path: "c.pem".into(),
                    key_path: Some("k.pem".into()),
                },
                CertPref::default(),
            ],
            ..NetPrefs::default()
        };
        let n = p.to_network();
        assert_eq!(n.proxy.url, "http://proxy.local:8080");
        assert_eq!(n.tls.ca_bundles, ["/etc/ca.pem"]);
        assert_eq!(n.tls.client_certs.len(), 1);
        assert_eq!(n.tls.min_version, Some(TlsVersion::V1_3));
        // A leftover URL is ignored unless the mode is Custom.
        let sys = NetPrefs {
            proxy_url: "http://x:1".into(),
            ..NetPrefs::default()
        };
        assert!(sys.to_network().proxy.url.is_empty());
    }

    #[test]
    fn proxy_url_validation() {
        assert!(validate_proxy_url("").is_ok());
        assert!(validate_proxy_url("http://proxy:8080").is_ok());
        assert!(validate_proxy_url("socks5h://127.0.0.1:1080").is_ok());
        assert!(validate_proxy_url("proxy:8080").is_err());
        assert!(validate_proxy_url("ftp://x").is_err());
        assert!(validate_proxy_url("http://").is_err());
    }

    #[test]
    fn persists_round_trip_and_survives_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("network.toml");
        let p = NetPrefs {
            timeout_ms: Some(1234),
            ca_bundles: vec!["a.pem".into()],
            verify_tls: false,
            ..NetPrefs::default()
        };
        p.save(&f);
        assert_eq!(NetPrefs::load(&f), p);
        std::fs::write(&f, "not toml [[[").unwrap();
        assert_eq!(NetPrefs::load(&f), NetPrefs::default());
        assert_eq!(
            NetPrefs::load(&dir.path().join("none")),
            NetPrefs::default()
        );
    }
}
