//! Problem reports for the desktop app and the CLI: system diagnostics, a
//! small local log, crash capture and prefilled GitHub issue links.
//!
//! Safe by default: nothing here talks to the network. Every text that may
//! end up in a report passes through [`Scrubber`] (secret detectors, header
//! and URL masking, environment values, home path). Collection contents,
//! request bodies and environment values are never collected.

pub mod crash;
pub mod issue;
pub mod log;
pub mod scrub;

use std::path::{Path, PathBuf};

use serde::Serialize;

pub use crash::CrashReport;
pub use scrub::Scrubber;

/// Version of this build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Git commit of this build (`unknown` when built without git).
pub const COMMIT: &str = env!("RIGEL_GIT_COMMIT");
/// Log lines included in a report.
pub const LOG_LINES: usize = 50;

/// Where diagnostics (log, crash reports) live: `<data dir>/diagnostics`.
/// `RIGEL_DATA_DIR` moves it, like the rest of the app data.
pub fn default_dir() -> Option<PathBuf> {
    std::env::var_os("RIGEL_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            directories::ProjectDirs::from("dev", "rigel", "Rigel")
                .map(|d| d.data_local_dir().to_owned())
        })
        .map(|d| d.join("diagnostics"))
}

/// Crash reports directory under a diagnostics directory.
pub fn crash_dir(diag_dir: &Path) -> PathBuf {
    diag_dir.join("crashes")
}

/// What a report says about the app and the machine. Never collection
/// contents, request bodies or environment values.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Diagnostics {
    /// Program (`rigel-desktop`, `rigel`).
    pub app: String,
    /// App version.
    pub version: String,
    /// Git commit of the build.
    pub commit: String,
    /// OS name and version.
    pub os: String,
    /// CPU architecture.
    pub arch: String,
    /// How it was installed (app bundle, Homebrew, cargo, source build…).
    pub install: String,
    /// UI scale and theme (desktop only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<String>,
    /// The screen or tool that was open (desktop only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
    /// The last error the app showed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The last lines of the local log.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub log_tail: Vec<String>,
    /// A crash being reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crash: Option<CrashReport>,
    /// One request/response exchange the user chose to attach (from the
    /// network log), already masked; scrubbed again with everything else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange: Option<String>,
}

impl Diagnostics {
    /// Version, OS, architecture and install type of this process.
    pub fn system(app: &str) -> Self {
        Self {
            app: app.to_owned(),
            version: VERSION.to_owned(),
            commit: COMMIT.to_owned(),
            os: os_name(),
            arch: std::env::consts::ARCH.to_owned(),
            install: std::env::current_exe()
                .map(|p| install_kind(&p.to_string_lossy()).to_owned())
                .unwrap_or_else(|_| "unknown".into()),
            ..Default::default()
        }
    }

    /// Add the last [`LOG_LINES`] lines of the log in `dir`.
    pub fn with_log(mut self, dir: &Path) -> Self {
        self.log_tail = log::tail(dir, LOG_LINES);
        self
    }

    /// Mask every free-text field (log lines, errors, crash text, screen names).
    pub fn scrubbed(mut self, s: &Scrubber) -> Self {
        let f = |o: Option<String>| o.map(|t| s.scrub(&t));
        self.ui = f(self.ui.take());
        self.screen = f(self.screen.take());
        self.last_error = f(self.last_error.take());
        self.log_tail = self.log_tail.iter().map(|l| s.scrub(l)).collect();
        self.exchange = f(self.exchange.take());
        if let Some(c) = self.crash.as_mut() {
            c.message = s.scrub(&c.message);
            c.location = c.location.as_deref().map(|l| s.scrub(l));
            c.thread = c.thread.as_deref().map(|l| s.scrub(l));
            c.backtrace = c.backtrace.as_deref().map(|l| s.scrub(l));
        }
        self
    }

    /// `0.1.0 (abc1234)`.
    pub fn version_line(&self) -> String {
        format!("{} ({})", self.version, self.commit)
    }

    /// `macOS 15.2 (aarch64)`.
    pub fn os_line(&self) -> String {
        format!("{} ({})", self.os, self.arch)
    }

    /// The plain-text block shown in the preview and sent as "Diagnostics".
    pub fn to_text(&self) -> String {
        let mut s = format!(
            "App: {} {}\nOS: {}\nInstall: {}\n",
            self.app,
            self.version_line(),
            self.os_line(),
            self.install
        );
        if let Some(u) = &self.ui {
            s.push_str(&format!("UI: {u}\n"));
        }
        if let Some(sc) = &self.screen {
            s.push_str(&format!("Screen: {sc}\n"));
        }
        if let Some(e) = &self.last_error {
            s.push_str(&format!("Last error: {e}\n"));
        }
        if let Some(c) = &self.crash {
            s.push('\n');
            s.push_str(&c.to_text());
        }
        if let Some(x) = &self.exchange {
            s.push_str("\nRequest (from the network log):\n");
            s.push_str(x);
            if !x.ends_with('\n') {
                s.push('\n');
            }
        }
        if !self.log_tail.is_empty() {
            s.push_str(&format!("\nLog (last {} lines):\n", self.log_tail.len()));
            for l in &self.log_tail {
                s.push_str(l);
                s.push('\n');
            }
        }
        s
    }
}

/// Classify an executable path into an install type (the path itself is never reported).
pub fn install_kind(exe: &str) -> &'static str {
    let p = exe.replace('\\', "/");
    if p.contains("/target/release/") || p.contains("/target/debug/") {
        "source build"
    } else if p.contains("/Cellar/") || p.contains("/homebrew/") || p.contains("/linuxbrew/") {
        "Homebrew"
    } else if p.contains("/.cargo/bin/") {
        "cargo install"
    } else if p.contains(".app/Contents/MacOS/") {
        "app bundle"
    } else if p.starts_with("/usr/bin/") || p.starts_with("/usr/local/bin/") {
        "system package"
    } else if p.contains("/Program Files") || p.contains("/AppData/Local/Programs/") {
        "Windows installer"
    } else if p.starts_with("/snap/") {
        "snap"
    } else if p.contains("/flatpak/") {
        "flatpak"
    } else {
        "unknown"
    }
}

/// OS name and version, best effort and without spawning processes.
pub fn os_name() -> String {
    match std::env::consts::OS {
        "macos" => {
            let v = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
                .ok()
                .and_then(|s| plist_value(&s, "ProductVersion"));
            match v {
                Some(v) => format!("macOS {v}"),
                None => "macOS".into(),
            }
        }
        "linux" => std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| {
                s.lines().find_map(|l| {
                    l.strip_prefix("PRETTY_NAME=")
                        .map(|v| v.trim_matches('"').to_owned())
                })
            })
            .map(|v| format!("Linux ({v})"))
            .unwrap_or_else(|| "Linux".into()),
        "windows" => "Windows".into(),
        other => other.to_owned(),
    }
}

/// `<key>K</key><string>V</string>` → `V`.
fn plist_value(xml: &str, key: &str) -> Option<String> {
    let i = xml.find(&format!("<key>{key}</key>"))?;
    let rest = &xml[i..];
    let a = rest.find("<string>")? + "<string>".len();
    let b = rest[a..].find("</string>")?;
    Some(rest[a..a + b].trim().to_owned())
}

/// The current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc(secs)
}

/// Format Unix seconds as RFC 3339 UTC.
pub fn format_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attached_exchange_is_scrubbed_and_shown() {
        let s = Scrubber::new(Some("/Users/ann"), None, []);
        let d = Diagnostics {
            exchange: Some(
                "GET https://api.test/x?token=abc123\nAuthorization: Bearer abcdefgh123\n".into(),
            ),
            ..Diagnostics::system("rigel-desktop")
        }
        .scrubbed(&s);
        let t = d.to_text();
        assert!(t.contains("Request (from the network log):"), "{t}");
        assert!(!t.contains("abc123") && !t.contains("abcdefgh123"), "{t}");
    }

    #[test]
    fn utc_formatting_matches_known_dates() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(1_796_212_799), "2026-12-02T11:59:59Z");
    }

    #[test]
    fn install_kinds() {
        assert_eq!(
            install_kind("/Applications/Rigel.app/Contents/MacOS/rigel-desktop"),
            "app bundle"
        );
        assert_eq!(
            install_kind("/opt/homebrew/Cellar/rigel/0.1/bin/rigel"),
            "Homebrew"
        );
        assert_eq!(install_kind("/Users/a/.cargo/bin/rigel"), "cargo install");
        assert_eq!(
            install_kind("/w/rigel/target/release/rigel"),
            "source build"
        );
        assert_eq!(
            install_kind(r"C:\Program Files\Rigel\rigel.exe"),
            "Windows installer"
        );
        assert_eq!(install_kind("/tmp/x"), "unknown");
    }

    #[test]
    fn plist_version() {
        let x = "<dict><key>ProductName</key><string>macOS</string><key>ProductVersion</key>\n<string>15.2</string></dict>";
        assert_eq!(plist_value(x, "ProductVersion").as_deref(), Some("15.2"));
    }

    #[test]
    fn system_diagnostics_hold_no_paths_and_render_as_text() {
        let d = Diagnostics::system("rigel");
        assert_eq!(d.version, VERSION);
        assert!(!d.commit.is_empty());
        assert!(!d.install.contains('/'));
        let t = d.to_text();
        assert!(t.starts_with(&format!("App: rigel {VERSION} (")));
        assert!(t.contains(&format!("({})", std::env::consts::ARCH)));
    }

    #[test]
    fn scrubbed_diagnostics_never_show_secrets_or_home() {
        let s = Scrubber::new(Some("/Users/ann"), None, []);
        let d = Diagnostics {
            last_error: Some("Cannot send to https://x.io/?k=v: Bearer abcdefgh123".into()),
            screen: Some("/Users/ann/col".into()),
            log_tail: vec!["ERROR AKIAZ7QW3RT5YU8IO2PL rejected".into()],
            crash: Some(crash::report(
                "r",
                "m",
                None,
                None,
                Some("at /Users/ann/x.rs".into()),
            )),
            ..Diagnostics::system("rigel")
        }
        .scrubbed(&s);
        let t = d.to_text();
        for bad in ["k=v", "abcdefgh123", "AKIAZ7QW3RT5YU8IO2PL", "/Users/ann"] {
            assert!(!t.contains(bad), "{bad} in {t}");
        }
        assert!(t.contains("Screen: ~/col"));
    }
}
