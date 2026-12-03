//! Fetch, verify and evaluate the release manifest.

use std::time::Duration;

use url::Url;

use crate::UpdateError;
use crate::install::InstallKind;
use crate::keys::TrustedKeys;
use crate::manifest::{Asset, Channel, MAX_MANIFEST_BYTES, Manifest};
use crate::platform::{self, Product};
use crate::policy::Effective;
use crate::version::Version;

/// Where releases are published.
pub const DEFAULT_BASE_URL: &str = "https://github.com/manish59/rigel/releases/latest/download";

/// Debug builds only: replace the base URL (a local fixture server).
pub const BASE_URL_ENV: &str = "RIGEL_UPDATE_BASE_URL";

/// Time allowed for fetching the manifest and its signature.
pub const MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Largest signature file accepted, in bytes.
const MAX_SIG_BYTES: usize = 4096;

/// How update traffic reaches the internet (mirrors the app's proxy setting).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Proxy {
    /// `HTTP(S)_PROXY`, `ALL_PROXY`, `NO_PROXY` from the environment.
    #[default]
    System,
    /// Direct connections.
    None,
    /// A fixed proxy.
    Custom {
        /// Proxy URL (`http://`, `https://`, `socks5://`).
        url: String,
        /// Comma-separated bypass list.
        no_proxy: String,
    },
}

/// True for https, or http to a loopback host (local mirrors and tests).
pub fn secure_url(u: &Url) -> bool {
    match u.scheme() {
        "https" => true,
        "http" => match u.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            None => false,
        },
        _ => false,
    }
}

/// An HTTP client for update traffic: the given proxy, a plain User-Agent, https-only
/// redirects, and `total` as the whole-request timeout (`None` for downloads, which use a
/// 30 s read timeout instead).
pub fn client(
    proxy: &Proxy,
    user_agent: &str,
    total: Option<Duration>,
) -> Result<reqwest::Client, UpdateError> {
    let mut b = reqwest::Client::builder()
        .user_agent(user_agent)
        .connect_timeout(MANIFEST_TIMEOUT)
        .read_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 8 {
                attempt.error("too many redirects")
            } else if !secure_url(attempt.url()) {
                attempt.error("redirect to an insecure URL")
            } else {
                attempt.follow()
            }
        }));
    if let Some(t) = total {
        b = b.timeout(t);
    }
    b = match proxy {
        Proxy::System => b,
        Proxy::None => b.no_proxy(),
        Proxy::Custom { url, no_proxy } => {
            let p = reqwest::Proxy::all(url.as_str())
                .map_err(|e| UpdateError::Network(format!("bad proxy URL: {e}")))?
                .no_proxy(reqwest::NoProxy::from_string(no_proxy));
            b.proxy(p)
        }
    };
    b.build().map_err(|e| UpdateError::Network(e.to_string()))
}

/// Everything a check needs.
#[derive(Debug, Clone)]
pub struct CheckConfig {
    /// Which program.
    pub product: Product,
    /// The running version.
    pub current: Version,
    /// Channel to follow.
    pub channel: Channel,
    /// Policy pin.
    pub pin: Option<Version>,
    /// Policy mirror (or a debug override); `None` uses GitHub Releases.
    pub base_url: Option<String>,
    /// Manifest asset key for this platform.
    pub target: String,
    /// Trusted signing keys.
    pub keys: TrustedKeys,
    /// Proxy.
    pub proxy: Proxy,
    /// Manifest timeout.
    pub timeout: Duration,
}

impl CheckConfig {
    /// The configuration for this build under `eff` (release keys, this platform).
    pub fn new(product: Product, eff: &Effective, kind: &InstallKind, proxy: Proxy) -> Self {
        #[allow(unused_mut)]
        let mut base_url = eff.base_url.clone();
        #[cfg(debug_assertions)]
        if base_url.is_none() {
            base_url = std::env::var(BASE_URL_ENV).ok().filter(|s| !s.is_empty());
        }
        Self {
            product,
            current: Version::current(),
            channel: eff.channel,
            pin: eff.pin.clone(),
            base_url,
            target: platform::target_key(product, kind.variant(product)),
            keys: TrustedKeys::release(),
            proxy,
            timeout: MANIFEST_TIMEOUT,
        }
    }

    /// The manifest URL. A pin without a mirror reads that release's own manifest.
    pub fn manifest_url(&self) -> Result<Url, UpdateError> {
        let base = match (&self.base_url, &self.pin) {
            (Some(b), _) => b.clone(),
            (None, Some(pin)) => {
                format!("https://github.com/manish59/rigel/releases/download/v{pin}")
            }
            (None, None) => DEFAULT_BASE_URL.to_owned(),
        };
        let text = format!(
            "{}/{}",
            base.trim_end_matches('/'),
            self.channel.manifest_file()
        );
        let url = Url::parse(&text).map_err(|e| UpdateError::Manifest(format!("{text}: {e}")))?;
        if !secure_url(&url) {
            return Err(UpdateError::Insecure(text));
        }
        Ok(url)
    }
}

/// An update this build may install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// New version.
    pub version: Version,
    /// Channel it came from.
    pub channel: Channel,
    /// Publication time (RFC 3339).
    pub pub_date: String,
    /// Release notes (Markdown).
    pub notes: String,
    /// The file for this platform.
    pub asset: Asset,
    /// Manifest key of that file.
    pub target: String,
    /// The running version is below `min_supported`.
    pub required: bool,
    /// Older than the running version (allowed only by a policy pin).
    pub downgrade: bool,
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to install.
    UpToDate {
        /// Newest version the server offered.
        latest: Version,
        /// Why an offered version was not taken (downgrade, pin).
        note: Option<String>,
    },
    /// An update is available.
    Available(Release),
}

/// Download at most `max` bytes from `url`.
pub(crate) async fn fetch(
    client: &reqwest::Client,
    url: &Url,
    max: usize,
) -> Result<Vec<u8>, UpdateError> {
    let net = |e: reqwest::Error| UpdateError::Network(e.without_url().to_string());
    let mut resp = client.get(url.clone()).send().await.map_err(net)?;
    if !resp.status().is_success() {
        return Err(UpdateError::Http {
            url: url.to_string(),
            status: resp.status().as_u16(),
        });
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(net)? {
        if out.len() + chunk.len() > max {
            return Err(UpdateError::Manifest(format!(
                "{url} is larger than {max} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Fetch the manifest and signature, verify them and decide.
pub async fn check(cfg: &CheckConfig) -> Result<Verdict, UpdateError> {
    if cfg.keys.is_empty() {
        return Err(UpdateError::NoKeys);
    }
    let url = cfg.manifest_url()?;
    let sig_url =
        Url::parse(&format!("{url}.sig")).map_err(|e| UpdateError::Manifest(e.to_string()))?;
    let ua = platform::user_agent(cfg.product, &cfg.current.to_string());
    let http = client(&cfg.proxy, &ua, Some(cfg.timeout))?;
    let (body, sig) = tokio::try_join!(
        fetch(&http, &url, MAX_MANIFEST_BYTES),
        fetch(&http, &sig_url, MAX_SIG_BYTES)
    )?;
    let sig = String::from_utf8(sig).map_err(|_| UpdateError::Signature)?;
    cfg.keys.verify(&body, &sig)?;
    let manifest = Manifest::parse(&body)?;
    evaluate(&manifest, cfg)
}

/// Decide on a verified manifest: channel, pin, downgrade, platform asset.
pub fn evaluate(m: &Manifest, cfg: &CheckConfig) -> Result<Verdict, UpdateError> {
    if m.channel != cfg.channel {
        return Err(UpdateError::Channel {
            expected: cfg.channel.to_string(),
            got: m.channel.to_string(),
        });
    }
    let latest = m.version()?;
    let mut downgrade = false;
    if let Some(pin) = &cfg.pin {
        if latest != *pin {
            return Ok(Verdict::UpToDate {
                latest,
                note: Some(format!(
                    "Your organization pins Rigel to {pin}; the {} channel offers {}.",
                    cfg.channel, m.version
                )),
            });
        }
        if *pin == cfg.current {
            return Ok(Verdict::UpToDate {
                latest,
                note: Some(format!("Pinned to {pin} by your organization.")),
            });
        }
        downgrade = *pin < cfg.current;
    } else if latest <= cfg.current {
        let note = (latest < cfg.current).then(|| {
            format!("The server offered {latest}, older than this version; it was ignored.")
        });
        return Ok(Verdict::UpToDate { latest, note });
    }
    let asset = m
        .assets
        .get(&cfg.target)
        .cloned()
        .ok_or_else(|| UpdateError::NoAsset(cfg.target.clone()))?;
    let u = Url::parse(&asset.url).map_err(|e| UpdateError::Manifest(e.to_string()))?;
    if !secure_url(&u) {
        return Err(UpdateError::Insecure(asset.url));
    }
    let required = m
        .min_supported
        .as_deref()
        .and_then(|v| v.parse::<Version>().ok())
        .is_some_and(|min| cfg.current < min);
    Ok(Verdict::Available(Release {
        version: latest,
        channel: m.channel,
        pub_date: m.pub_date.clone(),
        notes: m.notes.clone(),
        asset,
        target: cfg.target.clone(),
        required,
        downgrade,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_urls() {
        let ok = |s: &str| secure_url(&Url::parse(s).unwrap());
        assert!(ok("https://x.example/a"));
        assert!(ok("http://127.0.0.1:9/a") && ok("http://[::1]/a") && ok("http://localhost/a"));
        assert!(!ok("http://example.com/a") && !ok("ftp://x/a") && !ok("file:///etc/passwd"));
    }

    #[test]
    fn manifest_urls() {
        let mut c = CheckConfig {
            product: Product::Cli,
            current: Version::new(1, 0, 0),
            channel: Channel::Beta,
            pin: None,
            base_url: None,
            target: "cli-linux-x86_64".into(),
            keys: TrustedKeys::default(),
            proxy: Proxy::None,
            timeout: MANIFEST_TIMEOUT,
        };
        assert_eq!(
            c.manifest_url().unwrap().as_str(),
            "https://github.com/manish59/rigel/releases/latest/download/latest-beta.json"
        );
        c.pin = Some(Version::new(1, 4, 2));
        assert_eq!(
            c.manifest_url().unwrap().as_str(),
            "https://github.com/manish59/rigel/releases/download/v1.4.2/latest-beta.json"
        );
        c.base_url = Some("https://mirror.corp/rigel/".into());
        assert_eq!(
            c.manifest_url().unwrap().as_str(),
            "https://mirror.corp/rigel/latest-beta.json"
        );
        c.base_url = Some("http://mirror.corp".into());
        assert!(matches!(c.manifest_url(), Err(UpdateError::Insecure(_))));
    }
}
