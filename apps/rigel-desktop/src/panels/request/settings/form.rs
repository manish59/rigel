//! Pure edit operations for the Settings panel: every function mutates a
//! `RequestSettings` the way one form control would. No gpui here, so all of
//! it is unit tested.

use rigel_model::{
    ClientCert, HttpVersion, NetworkSettings, ProxyMode, RequestSettings, TlsVersion,
};

/// Longest timeout the form accepts (one day).
pub const MAX_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;

/// A text control and where its value goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTarget {
    /// Request timeout in milliseconds.
    Timeout,
    /// Custom proxy URL.
    ProxyUrl,
    /// Proxy user name.
    ProxyUser,
    /// Proxy password.
    ProxyPass,
    /// Proxy bypass list.
    NoProxy,
    /// Host pattern of client certificate `n`.
    CertHost(usize),
    /// PKCS#12 passphrase / key passphrase of client certificate `n`.
    CertPass(usize),
}

/// A path control and where its value goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathTarget {
    /// Append a CA bundle.
    CaBundle,
    /// Certificate file of client certificate `n`.
    CertFile(usize),
    /// Private key file of client certificate `n`.
    KeyFile(usize),
}

/// Parse the timeout field: blank means "use the default".
pub fn parse_timeout(text: &str) -> Result<Option<u64>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let n: u64 = t
        .parse()
        .map_err(|_| "Enter a whole number of milliseconds".to_owned())?;
    if n == 0 {
        return Err("Timeout must be greater than 0 (leave blank for the default)".into());
    }
    if n > MAX_TIMEOUT_MS {
        return Err("Timeout is limited to 24 hours".into());
    }
    Ok(Some(n))
}

/// The network overrides, created on first use.
pub fn net_mut(s: &mut RequestSettings) -> &mut NetworkSettings {
    s.network.get_or_insert_with(NetworkSettings::default)
}

/// Turn the per-request network override on (defaults) or off.
pub fn set_network_override(s: &mut RequestSettings, on: bool) {
    s.network = on.then(NetworkSettings::default);
}

fn opt(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

fn cert_mut(s: &mut RequestSettings, ix: usize) -> Option<&mut ClientCert> {
    net_mut(s).tls.client_certs.get_mut(ix)
}

/// Apply text to a control. A timeout that does not parse is reported and
/// leaves the settings untouched.
pub fn set_text(s: &mut RequestSettings, target: TextTarget, text: &str) -> Result<(), String> {
    match target {
        TextTarget::Timeout => s.timeout_ms = parse_timeout(text)?,
        TextTarget::ProxyUrl => net_mut(s).proxy.url = text.trim().to_owned(),
        TextTarget::ProxyUser => net_mut(s).proxy.username = opt(text),
        TextTarget::ProxyPass => net_mut(s).proxy.password = opt(text),
        TextTarget::NoProxy => net_mut(s).proxy.no_proxy = text.trim().to_owned(),
        TextTarget::CertHost(i) => {
            if let Some(c) = cert_mut(s, i) {
                c.host = text.trim().to_owned();
            }
        }
        TextTarget::CertPass(i) => {
            if let Some(c) = cert_mut(s, i) {
                c.passphrase = opt(text);
            }
        }
    }
    Ok(())
}

/// Store a picked file path (already collection-relative or absolute).
pub fn set_path(s: &mut RequestSettings, target: PathTarget, stored: String) {
    match target {
        PathTarget::CaBundle => {
            let list = &mut net_mut(s).tls.ca_bundles;
            if !list.contains(&stored) {
                list.push(stored);
            }
        }
        PathTarget::CertFile(i) => {
            if let Some(c) = cert_mut(s, i) {
                c.cert_path = stored;
            }
        }
        PathTarget::KeyFile(i) => {
            if let Some(c) = cert_mut(s, i) {
                c.key_path = Some(stored);
            }
        }
    }
}

/// Remove CA bundle `i`.
pub fn remove_ca(s: &mut RequestSettings, i: usize) {
    let list = &mut net_mut(s).tls.ca_bundles;
    if i < list.len() {
        list.remove(i);
    }
}

/// Append an empty client certificate that applies to every host.
pub fn add_cert(s: &mut RequestSettings) -> usize {
    let certs = &mut net_mut(s).tls.client_certs;
    certs.push(ClientCert {
        host: "*".into(),
        cert_path: String::new(),
        key_path: None,
        passphrase: None,
    });
    certs.len() - 1
}

/// Remove client certificate `i`.
pub fn remove_cert(s: &mut RequestSettings, i: usize) {
    let certs = &mut net_mut(s).tls.client_certs;
    if i < certs.len() {
        certs.remove(i);
    }
}

/// Clear the private key of client certificate `i` (PKCS#12 bundles have none).
pub fn clear_key(s: &mut RequestSettings, i: usize) {
    if let Some(c) = cert_mut(s, i) {
        c.key_path = None;
    }
}

/// Choose the proxy mode.
pub fn set_proxy_mode(s: &mut RequestSettings, m: ProxyMode) {
    net_mut(s).proxy.mode = m;
}

/// Choose the lowest accepted TLS version (`None` = engine default).
pub fn set_min_tls(s: &mut RequestSettings, v: Option<TlsVersion>) {
    net_mut(s).tls.min_version = v;
}

/// Choose the HTTP version policy.
pub fn set_http_version(s: &mut RequestSettings, v: HttpVersion) {
    net_mut(s).http_version = v;
}

/// Trust only the listed CA bundles.
pub fn set_replace_roots(s: &mut RequestSettings, on: bool) {
    net_mut(s).tls.replace_system_roots = on;
}

/// Human-readable problems with the current settings (shown inline; the
/// engine reports the same ones when sending).
pub fn warnings(s: &RequestSettings) -> Vec<String> {
    let mut out = Vec::new();
    let Some(n) = &s.network else { return out };
    if n.proxy.mode == ProxyMode::Custom {
        let u = n.proxy.url.trim();
        if u.is_empty() {
            out.push("Custom proxy needs a URL".to_owned());
        } else if !["http://", "https://", "socks5://", "socks5h://"]
            .iter()
            .any(|p| u.to_ascii_lowercase().starts_with(p))
            && !u.contains("{{")
        {
            out.push(
                "Proxy URL should start with http://, https://, socks5:// or socks5h://".into(),
            );
        }
    }
    if n.http_version == HttpVersion::Http3 && n.proxy.mode == ProxyMode::Custom {
        out.push("HTTP/3 cannot go through a proxy; choose Auto or turn the proxy off".into());
    }
    if n.tls.replace_system_roots && n.tls.ca_bundles.is_empty() {
        out.push("Trusting only custom CAs, but no CA bundle is selected".into());
    }
    for (i, c) in n.tls.client_certs.iter().enumerate() {
        if c.host.trim().is_empty() {
            out.push(format!("Client certificate {}: host is empty", i + 1));
        }
        if c.cert_path.trim().is_empty() {
            out.push(format!("Client certificate {}: no certificate file", i + 1));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_parsing() {
        assert_eq!(parse_timeout(""), Ok(None));
        assert_eq!(parse_timeout(" 2500 "), Ok(Some(2500)));
        assert!(parse_timeout("0").is_err());
        assert!(parse_timeout("-5").is_err());
        assert!(parse_timeout("1.5").is_err());
        assert!(parse_timeout("abc").is_err());
        assert!(parse_timeout("86400001").is_err());
        assert_eq!(parse_timeout("86400000"), Ok(Some(MAX_TIMEOUT_MS)));
    }

    #[test]
    fn invalid_timeout_leaves_settings_alone() {
        let mut s = RequestSettings {
            timeout_ms: Some(10),
            ..RequestSettings::default()
        };
        assert!(set_text(&mut s, TextTarget::Timeout, "x").is_err());
        assert_eq!(s.timeout_ms, Some(10));
        set_text(&mut s, TextTarget::Timeout, "").unwrap();
        assert_eq!(s.timeout_ms, None);
    }

    #[test]
    fn untouched_form_stays_default_and_unserialized() {
        let s = RequestSettings::default();
        assert!(s.network.is_none());
        let mut r = rigel_model::Request::new("r", "GET", "http://x");
        r.settings = s;
        assert!(!toml::to_string(&r).unwrap().contains("settings"));
    }

    #[test]
    fn every_field_round_trips_through_toml() {
        let mut s = RequestSettings {
            timeout_ms: Some(1500),
            follow_redirects: false,
            verify_tls: false,
            ..RequestSettings::default()
        };
        set_proxy_mode(&mut s, ProxyMode::Custom);
        set_text(&mut s, TextTarget::ProxyUrl, " socks5://127.0.0.1:1080 ").unwrap();
        set_text(&mut s, TextTarget::ProxyUser, "bob").unwrap();
        set_text(&mut s, TextTarget::ProxyPass, "pw").unwrap();
        set_text(&mut s, TextTarget::NoProxy, "localhost,.corp").unwrap();
        set_min_tls(&mut s, Some(TlsVersion::V1_3));
        set_http_version(&mut s, HttpVersion::Http1);
        set_replace_roots(&mut s, true);
        set_path(&mut s, PathTarget::CaBundle, "certs/ca.pem".into());
        let i = add_cert(&mut s);
        set_text(&mut s, TextTarget::CertHost(i), "*.example.com").unwrap();
        set_text(&mut s, TextTarget::CertPass(i), "pp").unwrap();
        set_path(&mut s, PathTarget::CertFile(i), "certs/c.pem".into());
        set_path(&mut s, PathTarget::KeyFile(i), "certs/k.pem".into());

        let mut r = rigel_model::Request::new("r", "GET", "http://x");
        r.settings = s.clone();
        let back: rigel_model::Request = toml::from_str(&toml::to_string(&r).unwrap()).unwrap();
        assert_eq!(back.settings, s);
        let n = back.settings.network.unwrap();
        assert_eq!(n.proxy.url, "socks5://127.0.0.1:1080");
        assert_eq!(
            n.tls.client_certs[0].key_path.as_deref(),
            Some("certs/k.pem")
        );
        assert!(warnings(&s).is_empty());
    }

    #[test]
    fn blank_optionals_become_none() {
        let mut s = RequestSettings::default();
        set_text(&mut s, TextTarget::ProxyUser, "u").unwrap();
        set_text(&mut s, TextTarget::ProxyUser, "").unwrap();
        assert_eq!(s.network.unwrap().proxy.username, None);
    }

    #[test]
    fn override_toggle_drops_overrides() {
        let mut s = RequestSettings::default();
        set_network_override(&mut s, true);
        assert!(s.network.as_ref().unwrap().is_default());
        set_http_version(&mut s, HttpVersion::Http2PriorKnowledge);
        set_network_override(&mut s, false);
        assert!(s.network.is_none());
    }

    #[test]
    fn cert_list_edits_are_bounds_safe() {
        let mut s = RequestSettings::default();
        set_text(&mut s, TextTarget::CertHost(3), "x").unwrap();
        set_path(&mut s, PathTarget::KeyFile(9), "k".into());
        remove_cert(&mut s, 4);
        remove_ca(&mut s, 4);
        clear_key(&mut s, 4);
        let a = add_cert(&mut s);
        let b = add_cert(&mut s);
        assert_eq!((a, b), (0, 1));
        set_path(&mut s, PathTarget::KeyFile(1), "k".into());
        remove_cert(&mut s, 0);
        let c = &s.network.unwrap().tls.client_certs;
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].key_path.as_deref(), Some("k"));
    }

    #[test]
    fn ca_bundles_are_deduplicated() {
        let mut s = RequestSettings::default();
        set_path(&mut s, PathTarget::CaBundle, "a.pem".into());
        set_path(&mut s, PathTarget::CaBundle, "a.pem".into());
        assert_eq!(s.network.as_ref().unwrap().tls.ca_bundles.len(), 1);
        remove_ca(&mut s, 0);
        assert!(s.network.unwrap().tls.ca_bundles.is_empty());
    }

    #[test]
    fn http3_with_a_proxy_is_flagged() {
        let mut s = RequestSettings::default();
        set_http_version(&mut s, HttpVersion::Http3);
        assert!(warnings(&s).is_empty());
        set_proxy_mode(&mut s, ProxyMode::Custom);
        set_text(&mut s, TextTarget::ProxyUrl, "http://proxy.local:8080").unwrap();
        assert!(warnings(&s)[0].contains("HTTP/3"));
    }

    #[test]
    fn warnings_cover_common_mistakes() {
        let mut s = RequestSettings::default();
        assert!(warnings(&s).is_empty());
        set_proxy_mode(&mut s, ProxyMode::Custom);
        assert_eq!(warnings(&s).len(), 1);
        set_text(&mut s, TextTarget::ProxyUrl, "proxy.local:8080").unwrap();
        assert!(warnings(&s)[0].contains("should start"));
        set_text(&mut s, TextTarget::ProxyUrl, "{{proxy}}").unwrap();
        assert!(warnings(&s).is_empty());
        set_replace_roots(&mut s, true);
        add_cert(&mut s);
        let w = warnings(&s);
        assert_eq!(w.len(), 2, "{w:?}");
    }
}
