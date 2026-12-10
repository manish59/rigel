//! Network layer: proxies, custom CAs, mTLS, TLS/HTTP version policy and
//! the per-request timing hooks. Builds the `reqwest::Client` that
//! [`crate::http::HttpClient`] caches.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{NoProxy, Proxy};
use rigel_model::{ClientCert, HttpVersion, NetworkSettings, ProxyMode, ProxySettings};

pub mod address;
pub(crate) mod h3;
pub(crate) mod pac;
pub(crate) mod timing;
mod tls;

pub use address::{AddressFilter, DenyPrivateAddresses, HostOverride, is_non_public};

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

/// Resolve a configured file path against the collection base directory
/// (absolute paths are returned unchanged).
pub(crate) fn resolve_path(base_dir: &Path, p: &str) -> PathBuf {
    let path = Path::new(p);
    if path.is_absolute() {
        path.to_owned()
    } else {
        base_dir.join(path)
    }
}

/// Size and modification time of a referenced file (`None` when unreadable).
type FileStamp = Option<(u64, Option<std::time::SystemTime>)>;

async fn stamp(path: &Path) -> FileStamp {
    tokio::fs::metadata(path)
        .await
        .ok()
        .map(|m| (m.len(), m.modified().ok()))
}

/// Everything that affects the built client. Secrets are compared by value
/// but never formatted (no `Debug`).
#[derive(Hash, PartialEq, Eq)]
pub(crate) struct CacheKey {
    verify: bool,
    base_dir: PathBuf,
    proxy_mode: u8,
    proxy_url: String,
    proxy_user: Option<String>,
    proxy_pass: Option<String>,
    no_proxy: String,
    ca_bundles: Vec<(String, FileStamp)>,
    replace_system_roots: bool,
    min_tls13: bool,
    http_version: u8,
    cert: Option<CertKey>,
    /// A per-request address filter is active: such requests never share a
    /// pooled connection with unfiltered ones.
    pub(crate) filtered: bool,
    /// Fingerprint of the host aliases the client resolves with: one client (and pool) per
    /// alias set, so a kept-alive connection made under other aliases is never reused.
    pub(crate) aliases: String,
}

#[derive(Hash, PartialEq, Eq)]
struct CertKey {
    host: String,
    cert_path: String,
    key_path: Option<String>,
    passphrase: Option<String>,
    cert_stamp: FileStamp,
    key_stamp: FileStamp,
}

/// Cache key over everything that affects the built client (settings and
/// the modification stamps of referenced files).
pub(crate) async fn cache_key(
    verify: bool,
    net: &NetworkSettings,
    cert: Option<&ClientCert>,
    base_dir: &Path,
) -> CacheKey {
    let mut ca_bundles = Vec::new();
    for p in &net.tls.ca_bundles {
        ca_bundles.push((p.clone(), stamp(&resolve_path(base_dir, p)).await));
    }
    let cert = match cert {
        Some(c) => Some(CertKey {
            host: c.host.clone(),
            cert_path: c.cert_path.clone(),
            key_path: c.key_path.clone(),
            passphrase: c.passphrase.clone(),
            cert_stamp: stamp(&resolve_path(base_dir, &c.cert_path)).await,
            key_stamp: match &c.key_path {
                Some(k) => stamp(&resolve_path(base_dir, k)).await,
                None => None,
            },
        }),
        None => None,
    };
    CacheKey {
        verify,
        base_dir: base_dir.to_owned(),
        proxy_mode: net.proxy.mode as u8,
        proxy_url: net.proxy.url.clone(),
        proxy_user: net.proxy.username.clone(),
        proxy_pass: net.proxy.password.clone(),
        no_proxy: net.proxy.no_proxy.clone(),
        ca_bundles,
        replace_system_roots: net.tls.replace_system_roots,
        min_tls13: matches!(net.tls.min_version, Some(rigel_model::TlsVersion::V1_3)),
        http_version: net.http_version as u8,
        cert,
        filtered: false,
        aliases: String::new(),
    }
}

/// `net` with its PAC proxy setting replaced by one entry of the PAC answer
/// (credentials and everything else stay as configured).
pub(crate) fn with_candidate(net: &NetworkSettings, c: &pac::Candidate) -> NetworkSettings {
    let mut out = net.clone();
    match c {
        pac::Candidate::Direct => {
            out.proxy.mode = ProxyMode::None;
            out.proxy.url.clear();
        }
        pac::Candidate::Proxy(u) => out.proxy.url = u.clone(),
    }
    out
}

/// Maximum number of cached clients before the least recently used goes.
const CACHE_CAPACITY: usize = 32;

/// Small LRU of built clients.
pub(crate) struct ClientCache<C: Clone = reqwest::Client> {
    map: HashMap<CacheKey, (C, u64)>,
    tick: u64,
}

impl<C: Clone> Default for ClientCache<C> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            tick: 0,
        }
    }
}

impl<C: Clone> ClientCache<C> {
    /// Look up a client, marking it most recently used.
    pub(crate) fn get(&mut self, key: &CacheKey) -> Option<C> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(key).map(|(c, used)| {
            *used = t;
            c.clone()
        })
    }

    /// Insert a client, evicting the least recently used one when full.
    pub(crate) fn insert(&mut self, key: CacheKey, client: C) {
        self.tick += 1;
        if self.map.len() >= CACHE_CAPACITY && !self.map.contains_key(&key) {
            // Ticks are unique, so exactly one entry has the minimum.
            if let Some(oldest) = self.map.values().map(|(_, used)| *used).min() {
                self.map.retain(|_, (_, used)| *used != oldest);
            }
        }
        self.map.insert(key, (client, self.tick));
    }

    /// Number of cached clients.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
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
    proxy_plan_with(p, &env)
}

fn proxy_plan_with(
    p: &ProxySettings,
    env: &dyn Fn(&[&str]) -> Option<String>,
) -> Result<ProxyPlan, String> {
    let has_creds = p.username.is_some();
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
            if pac::parse_source(&p.url).is_some() {
                return Err("internal error: a PAC proxy setting was not resolved".into());
            }
            let proxy = Proxy::all(p.url.trim()).map_err(|e| format!("invalid proxy URL: {e}"))?;
            Ok(ProxyPlan::List(vec![with_auth(
                proxy,
                &NoProxy::from_string(&p.no_proxy),
            )]))
        }
        ProxyMode::System if p.no_proxy.trim().is_empty() && !has_creds => Ok(ProxyPlan::Default),
        ProxyMode::System => {
            // Environment proxies plus the extra bypass entries and credentials.
            let mut list = p.no_proxy.trim().to_owned();
            if let Some(e) = env(&["NO_PROXY", "no_proxy"]) {
                list = if list.is_empty() {
                    e
                } else {
                    format!("{e},{list}")
                };
            }
            let no_proxy = NoProxy::from_string(&list);
            let err = |e: reqwest::Error| format!("invalid proxy in environment: {e}");
            // (kind, url): 0 = all, 1 = http, 2 = https.
            let mut found: Vec<(u8, String)> = Vec::new();
            if let Some(u) = env(&["ALL_PROXY", "all_proxy"]) {
                found.push((0, u));
            }
            if let Some(u) = env(&["HTTP_PROXY", "http_proxy"]) {
                found.push((1, u));
            }
            if let Some(u) = env(&["HTTPS_PROXY", "https_proxy"]) {
                found.push((2, u));
            }
            if found.is_empty() {
                // Nothing in the environment: keep reqwest's own discovery
                // (OS proxy settings) rather than silently going direct.
                return Ok(ProxyPlan::Default);
            }
            // One credential pair must never be sent to several different
            // proxies, nor override credentials embedded in a proxy URL.
            let mut hosts: Vec<String> = found
                .iter()
                .filter_map(|(_, u)| url::Url::parse(u).ok())
                .map(|u| {
                    format!(
                        "{}:{:?}",
                        u.host_str().unwrap_or(""),
                        u.port_or_known_default()
                    )
                })
                .collect();
            hosts.sort();
            hosts.dedup();
            if has_creds && hosts.len() > 1 {
                return Err(
                    "proxy credentials are ambiguous: the environment defines several \
                     different proxies; use a custom proxy URL instead"
                        .into(),
                );
            }
            let mut out = Vec::new();
            for (kind, u) in found {
                let embedded = url::Url::parse(&u)
                    .map(|x| !x.username().is_empty())
                    .unwrap_or(false);
                let proxy = match kind {
                    0 => Proxy::all(u),
                    1 => Proxy::http(u),
                    _ => Proxy::https(u),
                }
                .map_err(err)?;
                out.push(if embedded {
                    proxy.no_proxy(no_proxy.clone())
                } else {
                    with_auth(proxy, &no_proxy)
                });
            }
            Ok(ProxyPlan::List(out))
        }
    }
}

/// Adapts a shared `dyn CookieStore` to reqwest's sized `cookie_provider`.
struct DynJar(Arc<dyn reqwest::cookie::CookieStore>);

impl reqwest::cookie::CookieStore for DynJar {
    fn set_cookies(
        &self,
        headers: &mut dyn Iterator<Item = &reqwest::header::HeaderValue>,
        url: &url::Url,
    ) {
        self.0.set_cookies(headers, url)
    }
    fn cookies(&self, url: &url::Url) -> Option<reqwest::header::HeaderValue> {
        self.0.cookies(url)
    }
}

/// Build the HTTP/3 client for these settings (same roots, CAs, identity and
/// `verify_tls` as [`build_client`]). Reads CA/identity files.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_h3_client(
    jar: Arc<dyn reqwest::cookie::CookieStore>,
    user_agent: &str,
    verify: bool,
    net: &NetworkSettings,
    cert: Option<&ClientCert>,
    base_dir: &Path,
    connect_timeout: Duration,
    host_override: Option<HostOverride>,
) -> Result<h3::H3Client, String> {
    let net = h3::h3_net(net);
    let inputs = tls::load(&net, cert, base_dir).await?;
    let tls_cfg = tls::config(&net, verify, inputs)?;
    h3::H3Client::new(
        tls_cfg,
        host_override,
        connect_timeout,
        user_agent.to_owned(),
        jar,
    )
}

/// Does `host` match a `NO_PROXY`-style list (`*`, exact names, `.suffix`, `suffix`, IPs)?
fn bypasses_proxy(list: &str, host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    list.split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .any(|e| {
            let e = e.to_ascii_lowercase();
            e == "*"
                || e == host
                || e.strip_prefix('.')
                    .is_some_and(|s| host == s || host.ends_with(&e))
                || host.ends_with(&format!(".{e}"))
        })
}

/// Would `net` send a request to `url` through a proxy? (Settings only: a proxy the operating
/// system supplies on its own is not visible here.) HTTP/3 cannot use one.
pub(crate) fn proxy_applies(net: &NetworkSettings, url: &url::Url) -> bool {
    let host = url.host_str().unwrap_or("");
    match net.proxy.mode {
        ProxyMode::None => false,
        ProxyMode::Custom => {
            !net.proxy.url.trim().is_empty() && !bypasses_proxy(&net.proxy.no_proxy, host)
        }
        ProxyMode::System => {
            let configured =
                env(&["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"]).is_some();
            let no_proxy = format!(
                "{},{}",
                net.proxy.no_proxy,
                env(&["NO_PROXY", "no_proxy"]).unwrap_or_default()
            );
            configured && !bypasses_proxy(&no_proxy, host)
        }
    }
}

/// Build a client for these settings. Reads CA/identity files.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_client(
    jar: Arc<dyn reqwest::cookie::CookieStore>,
    user_agent: &str,
    verify: bool,
    net: &NetworkSettings,
    cert: Option<&ClientCert>,
    base_dir: &Path,
    connect_timeout: Duration,
    host_override: Option<HostOverride>,
) -> Result<reqwest::Client, String> {
    let inputs = tls::load(net, cert, base_dir).await?;
    let tls_cfg = tls::config(net, verify, inputs)?;
    let mut b = reqwest::Client::builder()
        .cookie_provider(Arc::new(DynJar(jar)))
        // Redirects are followed by `HttpClient::send` so credentials can be
        // stripped and the client certificate re-selected per hop.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .user_agent(user_agent)
        .dns_resolver(Arc::new(timing::TimingResolver {
            overrides: host_override,
        }))
        .connector_layer(timing::TimingLayer)
        .tls_backend_preconfigured(tls_cfg);
    b = match net.http_version {
        HttpVersion::Auto => b,
        HttpVersion::Http1 => b.http1_only(),
        HttpVersion::Http2PriorKnowledge => b.http2_prior_knowledge(),
        // Forced HTTP/3 never builds this client (see `h3`); Auto-style TCP otherwise.
        HttpVersion::Http3 => b,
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

    fn fake_env(
        pairs: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&[&str]) -> Option<String> {
        move |names: &[&str]| {
            names.iter().find_map(|n| {
                pairs
                    .iter()
                    .find(|(k, _)| k == n)
                    .map(|(_, v)| (*v).to_owned())
            })
        }
    }

    fn system(user: Option<&str>, no_proxy: &str) -> ProxySettings {
        ProxySettings {
            mode: ProxyMode::System,
            username: user.map(Into::into),
            password: user.map(|_| "pw".into()),
            no_proxy: no_proxy.into(),
            ..ProxySettings::default()
        }
    }

    #[test]
    fn system_proxy_with_credentials_is_not_left_to_reqwest_defaults() {
        let env = fake_env(&[("HTTP_PROXY", "http://proxy.corp:3128")]);
        let plan = proxy_plan_with(&system(Some("u"), ""), &env).unwrap();
        assert!(matches!(plan, ProxyPlan::List(ref l) if l.len() == 1));
    }

    #[test]
    fn system_proxy_credentials_refused_for_several_proxies() {
        let env = fake_env(&[
            ("HTTP_PROXY", "http://a.corp:3128"),
            ("HTTPS_PROXY", "http://b.corp:3128"),
        ]);
        let err = proxy_plan_with(&system(Some("u"), ""), &env).err().unwrap();
        assert!(err.contains("ambiguous"), "{err}");
        // Without credentials several proxies are fine.
        assert!(proxy_plan_with(&system(None, "x.local"), &env).is_ok());
        // The same proxy for both schemes is not ambiguous.
        let env = fake_env(&[
            ("HTTP_PROXY", "http://a.corp:3128"),
            ("HTTPS_PROXY", "http://a.corp:3128"),
        ]);
        assert!(proxy_plan_with(&system(Some("u"), ""), &env).is_ok());
    }

    #[test]
    fn system_proxy_without_env_keeps_discovery_despite_no_proxy() {
        let env = fake_env(&[]);
        let plan = proxy_plan_with(&system(None, "internal.local"), &env).unwrap();
        assert!(matches!(plan, ProxyPlan::Default));
    }

    #[tokio::test]
    async fn client_cache_evicts_least_recently_used() {
        let base = Path::new(".");
        let mut cache = ClientCache::default();
        let key = |i: usize| {
            let net = NetworkSettings {
                proxy: ProxySettings {
                    mode: ProxyMode::None,
                    no_proxy: format!("host{i}"),
                    ..ProxySettings::default()
                },
                ..NetworkSettings::default()
            };
            async move { cache_key(true, &net, None, base).await }
        };
        for i in 0..CACHE_CAPACITY {
            cache.insert(key(i).await, reqwest::Client::new());
        }
        assert_eq!(cache.len(), CACHE_CAPACITY);
        // Touch entry 0 so entry 1 becomes the oldest.
        assert!(cache.get(&key(0).await).is_some());
        cache.insert(key(1000).await, reqwest::Client::new());
        assert_eq!(cache.len(), CACHE_CAPACITY);
        assert!(cache.get(&key(0).await).is_some());
        assert!(cache.get(&key(1).await).is_none());
        assert!(cache.get(&key(1000).await).is_some());
    }

    #[tokio::test]
    async fn cache_key_distinguishes_every_setting_without_hash_collisions() {
        let base = Path::new(".");
        let a = NetworkSettings::default();
        let mut b = a.clone();
        b.proxy.password = Some("x".into());
        let (ka, kb) = (
            cache_key(true, &a, None, base).await,
            cache_key(true, &b, None, base).await,
        );
        assert!(ka != kb);
        assert!(ka == cache_key(true, &a, None, base).await);
        assert!(ka != cache_key(false, &a, None, base).await);
    }

    #[tokio::test]
    async fn http_version_is_part_of_the_client_cache_key() {
        let base = Path::new(".");
        let auto = NetworkSettings::default();
        let h3 = NetworkSettings {
            http_version: HttpVersion::Http3,
            ..NetworkSettings::default()
        };
        assert!(cache_key(true, &auto, None, base).await != cache_key(true, &h3, None, base).await);
    }

    #[test]
    fn proxy_applies_follows_mode_and_bypass_list() {
        let url = url::Url::parse("https://api.example.com/").unwrap();
        let net = |mode, u: &str, no: &str| NetworkSettings {
            proxy: ProxySettings {
                mode,
                url: u.into(),
                no_proxy: no.into(),
                ..ProxySettings::default()
            },
            ..NetworkSettings::default()
        };
        assert!(!proxy_applies(&net(ProxyMode::None, "", ""), &url));
        assert!(proxy_applies(
            &net(ProxyMode::Custom, "http://p:1", ""),
            &url
        ));
        assert!(!proxy_applies(&net(ProxyMode::Custom, "", ""), &url));
        assert!(!proxy_applies(
            &net(ProxyMode::Custom, "http://p:1", "other.test, .example.com"),
            &url
        ));
        assert!(!proxy_applies(
            &net(ProxyMode::Custom, "http://p:1", "*"),
            &url
        ));
    }
}
