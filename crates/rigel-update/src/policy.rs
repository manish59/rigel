//! Managed (MDM) update policy and its merge with the user's own settings.
//!
//! Sources, highest precedence first:
//! - macOS: `/Library/Managed Preferences/dev.rigel.Rigel.plist` (configuration profile for
//!   the app's bundle id, read with `plutil`), then `/Library/Application Support/Rigel/policy.toml`.
//! - Windows: `HKLM\Software\Policies\Rigel\Updates` (read with `reg query`), then
//!   `%ProgramData%\Rigel\policy.toml`.
//! - Linux: `/etc/rigel/policy.toml`.
//!
//! Every source uses the same keys under `updates`: `enabled`, `channel`, `pin_version`,
//! `base_url`, `auto_download`. A source that exists but cannot be read or validated
//! turns updates off (fail closed) and the reason is shown.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::Channel;
use crate::version::Version;

/// Debug builds only: read this policy file instead of the system locations.
pub const POLICY_ENV: &str = "RIGEL_UPDATE_POLICY";

/// The managed keys. `None` means "not managed; the user decides".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedUpdates {
    /// `false` turns every update check off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Channel to follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<Channel>,
    /// Exact version to install and stay on (may be older than the running one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_version: Option<String>,
    /// Base URL of an internal mirror holding `latest-<channel>.json(.sig)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Download updates without asking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_download: Option<bool>,
}

impl ManagedUpdates {
    /// Fill keys this source leaves unset from a lower-precedence source.
    pub fn fill_from(&mut self, lower: &ManagedUpdates) {
        self.enabled = self.enabled.or(lower.enabled);
        self.channel = self.channel.or(lower.channel);
        if self.pin_version.is_none() {
            self.pin_version.clone_from(&lower.pin_version);
        }
        if self.base_url.is_none() {
            self.base_url.clone_from(&lower.base_url);
        }
        self.auto_download = self.auto_download.or(lower.auto_download);
    }

    /// True when no key is set.
    pub fn is_empty(&self) -> bool {
        *self == ManagedUpdates::default()
    }

    /// Check values: the pin is semver, the base URL is https (http only for loopback).
    pub fn validate(&self) -> Result<(), String> {
        if let Some(p) = &self.pin_version {
            p.parse::<Version>()
                .map_err(|e| format!("pin_version: {e}"))?;
        }
        if let Some(u) = &self.base_url {
            let url = url::Url::parse(u).map_err(|e| format!("base_url: {e}"))?;
            if !crate::check::secure_url(&url) {
                return Err(format!("base_url must be https: {u}"));
            }
        }
        Ok(())
    }
}

/// Parse the `[updates]` table of a policy TOML file (other tables are ignored).
pub fn parse_toml(text: &str) -> Result<ManagedUpdates, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    match table.get("updates") {
        None => Ok(ManagedUpdates::default()),
        Some(v) => v
            .clone()
            .try_into::<ManagedUpdates>()
            .map_err(|e| format!("[updates]: {e}")),
    }
}

/// Parse a configuration profile converted to JSON (`plutil -convert json`): an `updates`
/// dictionary with the same keys.
pub fn parse_plist_json(text: &str) -> Result<ManagedUpdates, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    match v.get("updates") {
        None => Ok(ManagedUpdates::default()),
        Some(u) => serde_json::from_value(u.clone()).map_err(|e| format!("updates: {e}")),
    }
}

/// Parse `reg query HKLM\Software\Policies\Rigel\Updates` output: `enabled` and
/// `auto_download` as `REG_DWORD`, the rest as `REG_SZ`.
pub fn parse_reg_query(text: &str) -> Result<ManagedUpdates, String> {
    let mut m = ManagedUpdates::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(ty)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !ty.starts_with("REG_") {
            continue;
        }
        let value = parts.collect::<Vec<_>>().join(" ");
        let dword = || -> Result<bool, String> {
            let v = value.trim_start_matches("0x");
            u32::from_str_radix(v, 16)
                .map(|n| n != 0)
                .map_err(|_| format!("{name}: expected a REG_DWORD"))
        };
        match name.to_ascii_lowercase().as_str() {
            "enabled" => m.enabled = Some(dword()?),
            "auto_download" => m.auto_download = Some(dword()?),
            "channel" => m.channel = Some(value.parse()?),
            "pin_version" => m.pin_version = Some(value),
            "base_url" => m.base_url = Some(value),
            other => return Err(format!("unknown policy value {other:?}")),
        }
    }
    Ok(m)
}

/// How a policy source is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A TOML file with an `[updates]` table.
    Toml(PathBuf),
    /// A macOS configuration-profile plist (binary or XML).
    Plist(PathBuf),
    /// A Windows registry key.
    Registry(&'static str),
}

impl Source {
    fn label(&self) -> String {
        match self {
            Source::Toml(p) | Source::Plist(p) => p.display().to_string(),
            Source::Registry(k) => k.to_string(),
        }
    }
}

/// The merged managed policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Managed {
    /// Merged keys.
    pub updates: ManagedUpdates,
    /// Sources that set at least one key.
    pub sources: Vec<String>,
    /// A source existed but was unreadable or invalid (updates are then off).
    pub error: Option<String>,
}

impl Managed {
    /// True when an organization manages at least one key (or a broken policy exists).
    pub fn is_managed(&self) -> bool {
        !self.updates.is_empty() || self.error.is_some()
    }
}

/// System policy sources for this platform, highest precedence first.
pub fn system_sources() -> Vec<Source> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os(POLICY_ENV).filter(|p| !p.is_empty()) {
        return vec![Source::Toml(PathBuf::from(p))];
    }
    if cfg!(target_os = "macos") {
        vec![
            Source::Plist(PathBuf::from(
                "/Library/Managed Preferences/dev.rigel.Rigel.plist",
            )),
            Source::Toml(PathBuf::from(
                "/Library/Application Support/Rigel/policy.toml",
            )),
        ]
    } else if cfg!(windows) {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        vec![
            Source::Registry(r"HKLM\Software\Policies\Rigel\Updates"),
            Source::Toml(base.join("Rigel").join("policy.toml")),
        ]
    } else {
        vec![Source::Toml(PathBuf::from("/etc/rigel/policy.toml"))]
    }
}

/// Read one source: `Ok(None)` when it does not exist.
fn read_source(src: &Source) -> Result<Option<ManagedUpdates>, String> {
    match src {
        Source::Toml(p) => match read_if_exists(p)? {
            Some(t) => parse_toml(&t).map(Some),
            None => Ok(None),
        },
        Source::Plist(p) => {
            if !p.exists() {
                return Ok(None);
            }
            let out = std::process::Command::new("/usr/bin/plutil")
                .args(["-convert", "json", "-o", "-"])
                .arg(p)
                .output()
                .map_err(|e| format!("cannot run plutil: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            parse_plist_json(&String::from_utf8_lossy(&out.stdout)).map(Some)
        }
        Source::Registry(key) => {
            if !cfg!(windows) {
                return Ok(None);
            }
            let out = std::process::Command::new("reg")
                .args(["query", key])
                .output()
                .map_err(|e| format!("cannot run reg: {e}"))?;
            if !out.status.success() {
                // The key does not exist: nothing is managed there.
                return Ok(None);
            }
            parse_reg_query(&String::from_utf8_lossy(&out.stdout)).map(Some)
        }
    }
}

fn read_if_exists(p: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Read and merge `sources` (highest precedence first). Fails closed on a broken source.
pub fn load(sources: &[Source]) -> Managed {
    let mut out = Managed::default();
    for src in sources {
        match read_source(src).and_then(|m| {
            if let Some(m) = &m {
                m.validate()?;
            }
            Ok(m)
        }) {
            Ok(Some(m)) if !m.is_empty() => {
                out.updates.fill_from(&m);
                out.sources.push(src.label());
            }
            Ok(_) => {}
            Err(e) => {
                out.error = Some(format!("{}: {e}", src.label()));
                out.sources.push(src.label());
            }
        }
    }
    out
}

/// Read the system policy for this platform.
pub fn load_system() -> Managed {
    load(&system_sources())
}

/// The user's own update settings (persisted by the app).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettings {
    /// Check daily and 30 s after launch.
    pub check_automatically: bool,
    /// Download an available update in the background.
    pub auto_download: bool,
    /// Channel to follow.
    pub channel: Channel,
    /// Unix time of the last successful check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_checked: Option<u64>,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            check_automatically: true,
            auto_download: false,
            channel: default_channel(&Version::current()),
            last_checked: None,
        }
    }
}

/// The channel a fresh install follows: a pre-release build follows beta (pre-releases are
/// published only there, and stable releases are published to both), a release follows stable.
pub fn default_channel(running: &Version) -> Channel {
    if running.is_prerelease() {
        Channel::Beta
    } else {
        Channel::Stable
    }
}

/// Which settings an organization controls (shown locked).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Locked {
    /// Checking on or off.
    pub enabled: bool,
    /// Channel.
    pub channel: bool,
    /// Automatic download.
    pub auto_download: bool,
    /// Version pin.
    pub pin: bool,
    /// Mirror URL.
    pub base_url: bool,
}

/// User settings with the managed policy applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    /// Any check at all is allowed (`false`: off by policy, or a broken policy).
    pub enabled: bool,
    /// Check automatically.
    pub check_automatically: bool,
    /// Download automatically.
    pub auto_download: bool,
    /// Channel.
    pub channel: Channel,
    /// Pinned version.
    pub pin: Option<Version>,
    /// Mirror base URL.
    pub base_url: Option<String>,
    /// Which controls are locked.
    pub locked: Locked,
    /// True when an organization manages anything.
    pub managed: bool,
    /// Explanation shown in the managed banner, if any.
    pub notice: Option<String>,
    /// Where the policy came from.
    pub sources: Vec<String>,
}

/// Apply `managed` on top of `user`.
pub fn effective(user: &UserSettings, managed: &Managed) -> Effective {
    let m = &managed.updates;
    let mut e = Effective {
        enabled: true,
        check_automatically: m.enabled.unwrap_or(user.check_automatically),
        auto_download: m.auto_download.unwrap_or(user.auto_download),
        channel: m.channel.unwrap_or(user.channel),
        pin: m.pin_version.as_deref().and_then(|p| p.parse().ok()),
        base_url: m.base_url.clone(),
        locked: Locked {
            enabled: m.enabled.is_some(),
            channel: m.channel.is_some() || m.pin_version.is_some(),
            auto_download: m.auto_download.is_some(),
            pin: m.pin_version.is_some(),
            base_url: m.base_url.is_some(),
        },
        managed: managed.is_managed(),
        notice: None,
        sources: managed.sources.clone(),
    };
    if let Some(err) = &managed.error {
        e.enabled = false;
        e.check_automatically = false;
        e.auto_download = false;
        e.locked = Locked {
            enabled: true,
            channel: true,
            auto_download: true,
            pin: true,
            base_url: true,
        };
        e.notice = Some(format!(
            "Updates are off because the managed policy could not be read ({err}). Ask your administrator to fix it."
        ));
    } else if m.enabled == Some(false) {
        e.enabled = false;
        e.auto_download = false;
        e.locked.auto_download = true;
        e.locked.channel = true;
        e.notice = Some("Your organization has turned off updates for Rigel.".into());
    } else if let Some(pin) = &e.pin {
        e.notice = Some(format!("Your organization keeps Rigel at version {pin}."));
    } else if e.managed {
        e.notice = Some("Some update settings are managed by your organization.".into());
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_reads_only_the_updates_table() {
        let m = parse_toml(
            "version = 1\n[[rule]]\nid = \"x\"\n[updates]\nenabled = false\nchannel = \"beta\"\n",
        )
        .unwrap();
        assert_eq!(m.enabled, Some(false));
        assert_eq!(m.channel, Some(Channel::Beta));
        assert!(
            parse_toml("[updates]\nenabeld = true\n").is_err(),
            "typos fail"
        );
        assert!(parse_toml("x = 1").unwrap().is_empty());
    }

    #[test]
    fn plist_json_and_registry() {
        let m = parse_plist_json(r#"{"updates":{"pin_version":"1.2.0","auto_download":true}}"#)
            .unwrap();
        assert_eq!(m.pin_version.as_deref(), Some("1.2.0"));
        assert_eq!(m.auto_download, Some(true));
        let reg = "\r\nHKEY_LOCAL_MACHINE\\Software\\Policies\\Rigel\\Updates\r\n    enabled    REG_DWORD    0x0\r\n    channel    REG_SZ    beta\r\n    base_url    REG_SZ    https://mirror.corp/rigel\r\n";
        let m = parse_reg_query(reg).unwrap();
        assert_eq!(m.enabled, Some(false));
        assert_eq!(m.channel, Some(Channel::Beta));
        assert_eq!(m.base_url.as_deref(), Some("https://mirror.corp/rigel"));
        assert!(parse_reg_query("    bogus    REG_SZ    1").is_err());
    }

    #[test]
    fn precedence_and_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let hi = dir.path().join("hi.toml");
        let lo = dir.path().join("lo.toml");
        std::fs::write(&hi, "[updates]\nchannel = \"beta\"\n").unwrap();
        std::fs::write(
            &lo,
            "[updates]\nchannel = \"stable\"\nauto_download = false\n",
        )
        .unwrap();
        let m = load(&[Source::Toml(hi.clone()), Source::Toml(lo.clone())]);
        assert_eq!(m.updates.channel, Some(Channel::Beta));
        assert_eq!(m.updates.auto_download, Some(false));
        assert_eq!(m.sources.len(), 2);
        assert!(m.error.is_none());

        // Missing files are not managed.
        let none = load(&[Source::Toml(dir.path().join("missing.toml"))]);
        assert!(!none.is_managed());

        // A broken file turns updates off.
        std::fs::write(&lo, "[updates]\npin_version = \"latest\"\n").unwrap();
        let bad = load(&[Source::Toml(lo)]);
        assert!(bad.error.is_some());
        let e = effective(&UserSettings::default(), &bad);
        assert!(!e.enabled && !e.check_automatically && e.locked.channel);
        assert!(e.notice.unwrap().contains("could not be read"));

        // http mirrors are refused, loopback allowed.
        let m = ManagedUpdates {
            base_url: Some("http://mirror.corp/x".into()),
            ..Default::default()
        };
        assert!(m.validate().is_err());
        let m = ManagedUpdates {
            base_url: Some("http://127.0.0.1:8080/x".into()),
            ..Default::default()
        };
        assert!(m.validate().is_ok());
    }

    #[test]
    fn policy_disables_checks_and_locks() {
        let managed = Managed {
            updates: ManagedUpdates {
                enabled: Some(false),
                ..Default::default()
            },
            sources: vec!["/etc/rigel/policy.toml".into()],
            error: None,
        };
        let e = effective(&UserSettings::default(), &managed);
        assert!(!e.enabled && !e.check_automatically && e.locked.enabled && e.managed);
    }

    #[test]
    fn user_settings_apply_when_unmanaged_and_pin_locks_channel() {
        let user = UserSettings {
            check_automatically: false,
            auto_download: true,
            channel: Channel::Beta,
            last_checked: None,
        };
        let e = effective(&user, &Managed::default());
        assert!(e.enabled && !e.check_automatically && e.auto_download && !e.managed);
        assert_eq!(e.channel, Channel::Beta);
        assert_eq!(e.locked, Locked::default());

        let pinned = Managed {
            updates: ManagedUpdates {
                pin_version: Some("1.4.2".into()),
                ..Default::default()
            },
            sources: vec!["x".into()],
            error: None,
        };
        let e = effective(&user, &pinned);
        assert_eq!(e.pin.unwrap().to_string(), "1.4.2");
        assert!(e.locked.pin && e.locked.channel && !e.locked.enabled);
    }

    #[test]
    fn a_prerelease_build_follows_the_beta_channel() {
        let beta: Version = "0.9.0-beta.1".parse().unwrap();
        let release: Version = "1.0.0".parse().unwrap();
        assert_eq!(default_channel(&beta), Channel::Beta);
        assert_eq!(default_channel(&release), Channel::Stable);
        assert_eq!(
            UserSettings::default().channel,
            default_channel(&Version::current())
        );
    }
}
