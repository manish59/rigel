//! Capture settings and fault simulation for the inbox: what the servers
//! listen on, how much they keep, and how they misbehave on purpose (reject
//! recipients, answer 451, delay, scripted webhook answers). Saved as TOML in
//! the config directory. Pure logic, no gpui, unit tested.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use regex::Regex;
use rigel_capture::{CaptureOptions, Faults, HttpConfig, SmtpConfig, StoreConfig, WebhookRoute};
use serde::{Deserialize, Serialize};

/// The settings form, kept as text so a half-typed value is never lost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureSettings {
    /// SMTP listen port.
    pub smtp_port: String,
    /// HTTP (webhook and SMS fakes) listen port.
    pub http_port: String,
    /// Keep captured items on disk across restarts.
    pub persist: bool,
    /// Keep at most this many items.
    pub max_items: String,
    /// Largest accepted message or body, in KB.
    pub max_size_kb: String,
    /// Reject SMTP recipients matching this regex (empty = off).
    pub fail_rcpt: String,
    /// Reply code for a rejected recipient.
    pub fail_rcpt_code: String,
    /// Answer 451 to the first N messages.
    pub tempfail_first: String,
    /// Delay every SMTP answer, in ms.
    pub smtp_delay_ms: String,
    /// Webhook rules `[METHOD ]PATH=STATUS[:DELAY_MS]`, separated by `;`.
    pub hook_routes: String,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            smtp_port: rigel_capture::DEFAULT_SMTP.port().to_string(),
            http_port: rigel_capture::DEFAULT_HTTP.port().to_string(),
            persist: false,
            max_items: "1000".into(),
            max_size_kb: "10240".into(),
            fail_rcpt: String::new(),
            fail_rcpt_code: "550".into(),
            tempfail_first: "0".into(),
            smtp_delay_ms: "0".into(),
            hook_routes: String::new(),
        }
    }
}

fn num<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, String> {
    text.trim()
        .parse::<T>()
        .map_err(|_| format!("{what}: {:?} is not a valid number", text.trim()))
}

/// Parse one webhook rule `[METHOD ]PATH=STATUS[:DELAY_MS]`.
pub fn parse_route(spec: &str) -> Result<WebhookRoute, String> {
    let bad = |why: &str| {
        format!("Webhook rule {spec:?}: {why} (expected [METHOD ]PATH=STATUS[:DELAY_MS])")
    };
    let (lhs, rhs) = spec.rsplit_once('=').ok_or_else(|| bad("missing `=`"))?;
    let (method, path) = match lhs.trim().split_once(' ') {
        Some((m, p)) => (Some(m.trim().to_ascii_uppercase()), p.trim()),
        None => (None, lhs.trim()),
    };
    if !path.starts_with('/') {
        return Err(bad("the path must start with /"));
    }
    let (status, delay) = rhs.split_once(':').unwrap_or((rhs, "0"));
    let status: u16 = status.trim().parse().map_err(|_| bad("bad status"))?;
    if !(100..=599).contains(&status) {
        return Err(bad("status out of range"));
    }
    let mut route = WebhookRoute::new(path, status);
    route.method = method;
    route.delay = Duration::from_millis(delay.trim().parse().map_err(|_| bad("bad delay"))?);
    Ok(route)
}

impl CaptureSettings {
    /// Validate the form and build the server options. `data_dir` holds the
    /// persisted items when `persist` is on.
    pub fn to_options(&self, data_dir: &Path) -> Result<CaptureOptions, String> {
        let port = |t: &str, what: &str| -> Result<SocketAddr, String> {
            match t.trim().parse::<u16>() {
                Ok(p) if p > 0 => Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), p)),
                _ => Err(format!(
                    "{what} port: {:?} is not a port (1-65535)",
                    t.trim()
                )),
            }
        };
        let smtp = port(&self.smtp_port, "SMTP")?;
        let http = port(&self.http_port, "HTTP")?;
        if smtp.port() == http.port() {
            return Err("SMTP and HTTP need different ports".into());
        }
        let max_items: usize = num(&self.max_items, "Keep at most")?;
        if max_items == 0 {
            return Err("Keep at most: must be at least 1".into());
        }
        let max_kb: usize = num(&self.max_size_kb, "Largest message (KB)")?;
        let reject_rcpt = match self.fail_rcpt.trim() {
            "" => None,
            re => Some(
                Regex::new(re).map_err(|e| format!("Reject recipients: invalid pattern: {e}"))?,
            ),
        };
        let reject_code: u16 = num(&self.fail_rcpt_code, "Reject code")?;
        if !(400..=599).contains(&reject_code) {
            return Err("Reject code: use a 4xx (temporary) or 5xx (permanent) code".into());
        }
        let routes = self
            .hook_routes
            .split(';')
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(parse_route)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CaptureOptions {
            smtp: Some(smtp),
            http: Some(http),
            allow_remote: false,
            store: StoreConfig {
                max_items,
                max_message_bytes: max_kb.saturating_mul(1024),
                persist_dir: self.persist.then(|| data_dir.to_owned()),
            },
            smtp_config: SmtpConfig {
                faults: Faults {
                    reject_rcpt,
                    reject_code,
                    delay: Duration::from_millis(num(&self.smtp_delay_ms, "SMTP delay (ms)")?),
                    tempfail_first: num(&self.tempfail_first, "Answer 451 to the first")?,
                },
                ..SmtpConfig::default()
            },
            http_config: HttpConfig {
                routes,
                ..HttpConfig::default()
            },
            oidc: None,
        })
    }

    /// Environment lines for the app under test, ready to paste.
    pub fn app_snippet(&self) -> String {
        format!(
            "SMTP_HOST=127.0.0.1\nSMTP_PORT={}\nSMTP_SECURE=false\nWEBHOOK_BASE_URL=http://127.0.0.1:{}\n",
            self.smtp_port.trim(),
            self.http_port.trim()
        )
    }

    /// The settings file location.
    pub fn path() -> PathBuf {
        crate::model::config_dir().join("capture.toml")
    }

    /// Where persisted items live. On Windows the local (non-roaming) data
    /// folder, so captured traffic never syncs with a roaming profile.
    pub fn data_dir() -> PathBuf {
        if cfg!(windows) {
            crate::paths::data_dir().join("capture")
        } else {
            crate::model::config_dir().join("capture")
        }
    }

    /// Load from `path`; a missing or unreadable file gives the defaults.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Save to `path`, creating the folder.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_build_options() {
        let o = CaptureSettings::default()
            .to_options(Path::new("/tmp/x"))
            .unwrap();
        assert_eq!(o.smtp.unwrap().port(), 1025);
        assert_eq!(o.http.unwrap().port(), 8025);
        assert_eq!(o.store.max_items, 1000);
        assert!(o.store.persist_dir.is_none());
        assert!(o.smtp_config.faults.reject_rcpt.is_none());
    }

    #[test]
    fn faults_and_limits_map_through() {
        let s = CaptureSettings {
            persist: true,
            max_items: "50".into(),
            max_size_kb: "2".into(),
            fail_rcpt: "^bounce@".into(),
            fail_rcpt_code: "452".into(),
            tempfail_first: "2".into(),
            smtp_delay_ms: "250".into(),
            hook_routes: "POST /hooks/pay=500:100; /hooks/*=202".into(),
            ..CaptureSettings::default()
        };
        let o = s.to_options(Path::new("/data")).unwrap();
        assert_eq!(o.store.persist_dir.as_deref(), Some(Path::new("/data")));
        assert_eq!((o.store.max_items, o.store.max_message_bytes), (50, 2048));
        let f = &o.smtp_config.faults;
        assert!(f.reject_rcpt.as_ref().unwrap().is_match("bounce@x.io"));
        assert_eq!((f.reject_code, f.tempfail_first), (452, 2));
        assert_eq!(f.delay, Duration::from_millis(250));
        let r = &o.http_config.routes;
        assert_eq!(r.len(), 2);
        assert_eq!(
            (r[0].method.as_deref(), r[0].status, r[0].delay),
            (Some("POST"), 500, Duration::from_millis(100))
        );
        assert_eq!((r[1].path.as_str(), r[1].status), ("/hooks/*", 202));
    }

    #[test]
    fn bad_input_is_named() {
        let bad = |f: fn(&mut CaptureSettings)| {
            let mut s = CaptureSettings::default();
            f(&mut s);
            s.to_options(Path::new(".")).unwrap_err()
        };
        assert!(bad(|s| s.smtp_port = "x".into()).contains("SMTP port"));
        assert!(bad(|s| s.http_port = "1025".into()).contains("different ports"));
        assert!(bad(|s| s.fail_rcpt = "(".into()).contains("invalid pattern"));
        assert!(bad(|s| s.fail_rcpt_code = "200".into()).contains("4xx"));
        assert!(bad(|s| s.hook_routes = "nope".into()).contains("missing `=`"));
        assert!(bad(|s| s.hook_routes = "/a=999".into()).contains("out of range"));
        assert!(bad(|s| s.max_items = "0".into()).contains("at least 1"));
    }

    #[test]
    fn settings_persist_and_survive_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/capture.toml");
        let s = CaptureSettings {
            persist: true,
            fail_rcpt: "x".into(),
            ..CaptureSettings::default()
        };
        s.save(&path).unwrap();
        assert_eq!(CaptureSettings::load(&path), s);
        std::fs::write(&path, "not toml {{{").unwrap();
        assert_eq!(CaptureSettings::load(&path), CaptureSettings::default());
        assert_eq!(
            CaptureSettings::load(&dir.path().join("none.toml")),
            CaptureSettings::default()
        );
    }

    #[test]
    fn app_snippet_names_the_ports() {
        let s = CaptureSettings {
            smtp_port: "2525".into(),
            ..CaptureSettings::default()
        };
        let t = s.app_snippet();
        assert!(
            t.contains("SMTP_PORT=2525") && t.contains("WEBHOOK_BASE_URL=http://127.0.0.1:8025")
        );
    }
}
