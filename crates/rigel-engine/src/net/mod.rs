//! Network layer: proxies, custom CAs, mTLS, TLS/HTTP version policy and
//! the per-request timing hooks. Builds the `reqwest::Client` that
//! [`crate::http::HttpClient`] caches.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use reqwest::{NoProxy, Proxy};
use rigel_model::{ClientCert, HttpVersion, NetworkSettings, ProxyMode, ProxySettings};

pub(crate) mod timing;
mod tls;

/// Does `pattern` (`host`, `*.domain`, `*`, optional `:port`) match `host:port`?
pub fn host_matches(pattern: &str, host: &str, port: Option<u16>) -> bool {
    let (pat_host, pat_port) = match pattern.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            (h, p.parse::<u16>().ok())
        }
        _ => (pattern, None),
    };
    if let (Some(pp), Some(port)) = (pat_port, port)
        && pp != port
    {
        return false;
    }
    if pat_port.is_some() && port.is_none() {
        return false;
    }
    let pat_host = pat_host.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if pat_host == "*" {
        return true;
    }
    match pat_host.strip_prefix("*.") {
        Some(suffix) => host.len() > suffix.len() + 1 && host.ends_with(&format!(".{suffix}")),
        None => pat_host == host,
    }
}

/// The first client certificate whose host pattern matches `url`.
pub(crate) fn select_cert<'a>(net: &'a NetworkSettings, url: &url::Url) -> Option<&'a ClientCert> {
    let host = url.host_str()?;
    net.tls
        .client_certs
        .iter()
        .find(|c| host_matches(&c.host, host, url.port_or_known_default()))
}

async fn stamp(path: &str, h: &mut DefaultHasher) {
    match tokio::fs::metadata(path).await {
        Ok(m) => (m.len(), m.modified().ok()).hash(h),
        Err(_) => 0u8.hash(h),
    }
}

/// Cache key over everything that affects the built client (settings and
/// the modification stamps of referenced files).
pub(crate) async fn cache_key(
    follow: bool,
    verify: bool,
    net: &NetworkSettings,
    cert: Option<&ClientCert>,
) -> u64 {
    let mut h = DefaultHasher::new();
    (follow, verify).hash(&mut h);
    if net.is_default() {
        return h.finish();
    }
    format!("{net:?}").hash(&mut h);
    // Only the selected certificate matters, not the whole list.
    format!("{cert:?}").hash(&mut h);
    for p in &net.tls.ca_bundles {
        stamp(p, &mut h).await;
    }
    if let Some(c) = cert {
        stamp(&c.cert_path, &mut h).await;
        if let Some(k) = &c.key_path {
            stamp(k, &mut h).await;
        }
    }
    h.finish()
}

enum ProxyPlan {
    /// Leave reqwest's own environment handling in place.
    Default,
    Disabled,
    List(Vec<Proxy>),
}

fn env(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()))
}

fn proxy_plan(p: &ProxySettings) -> Result<ProxyPlan, String> {
    let with_auth = |proxy: Proxy, no_proxy: &Option<NoProxy>| {
        let proxy = match (&p.username, &p.password) {
            (Some(u), pw) => proxy.basic_auth(u, pw.as_deref().unwrap_or("")),
            _ => proxy,
        };
        proxy.no_proxy(no_proxy.clone())
    };
    match p.mode {
        ProxyMode::None => Ok(ProxyPlan::Disabled),
        ProxyMode::Custom => {
            if p.url.trim().is_empty() {
                return Err("proxy mode is custom but no proxy URL is set".into());
            }
            let proxy = Proxy::all(p.url.trim()).map_err(|e| format!("invalid proxy URL: {e}"))?;
            Ok(ProxyPlan::List(vec![with_auth(
                proxy,
                &NoProxy::from_string(&p.no_proxy),
            )]))
        }
        ProxyMode::System if p.no_proxy.trim().is_empty() => Ok(ProxyPlan::Default),
        ProxyMode::System => {
            // Environment proxies plus the extra bypass entries.
            let mut list = p.no_proxy.trim().to_owned();
            if let Some(e) = env(&["NO_PROXY", "no_proxy"]) {
                list = format!("{e},{list}");
            }
            let no_proxy = NoProxy::from_string(&list);
            let mut out = Vec::new();
            let err = |e: reqwest::Error| format!("invalid proxy in environment: {e}");
            if let Some(u) = env(&["ALL_PROXY", "all_proxy"]) {
                out.push(with_auth(Proxy::all(u).map_err(err)?, &no_proxy));
            }
            if let Some(u) = env(&["HTTP_PROXY", "http_proxy"]) {
                out.push(with_auth(Proxy::http(u).map_err(err)?, &no_proxy));
            }
            if let Some(u) = env(&["HTTPS_PROXY", "https_proxy"]) {
                out.push(with_auth(Proxy::https(u).map_err(err)?, &no_proxy));
            }
            Ok(if out.is_empty() {
                ProxyPlan::Disabled
            } else {
                ProxyPlan::List(out)
            })
        }
    }
}

/// Build a client for these settings. Reads CA/identity files.
pub(crate) async fn build_client(
    jar: Arc<reqwest::cookie::Jar>,
    user_agent: &str,
    follow: bool,
    verify: bool,
    net: &NetworkSettings,
    cert: Option<&ClientCert>,
) -> Result<reqwest::Client, String> {
    let inputs = tls::load(net, cert).await?;
    let tls_cfg = tls::config(net, verify, inputs)?;
    let mut b = reqwest::Client::builder()
        .cookie_provider(jar)
        .redirect(if follow {
            reqwest::redirect::Policy::limited(10)
        } else {
            reqwest::redirect::Policy::none()
        })
        .user_agent(user_agent)
        .dns_resolver(Arc::new(timing::TimingResolver))
        .connector_layer(timing::TimingLayer)
        .tls_backend_preconfigured(tls_cfg);
    b = match net.http_version {
        HttpVersion::Auto => b,
        HttpVersion::Http1 => b.http1_only(),
        HttpVersion::Http2PriorKnowledge => b.http2_prior_knowledge(),
    };
    b = match proxy_plan(&net.proxy)? {
        ProxyPlan::Default => b,
        ProxyPlan::Disabled => b.no_proxy(),
        ProxyPlan::List(list) => list.into_iter().fold(b, |b, p| b.proxy(p)),
    };
    b.build().map_err(|e| crate::http::error_chain(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_patterns() {
        assert!(host_matches(
            "api.example.com",
            "API.example.com",
            Some(443)
        ));
        assert!(host_matches("*.example.com", "a.example.com", None));
        assert!(!host_matches("*.example.com", "example.com", None));
        assert!(!host_matches("*.example.com", "evilexample.com", None));
        assert!(host_matches("*", "anything", Some(1)));
        assert!(host_matches("h:8443", "h", Some(8443)));
        assert!(!host_matches("h:8443", "h", Some(443)));
    }
}
