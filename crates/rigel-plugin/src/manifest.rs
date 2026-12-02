//! `rigel-plugin.toml`: what a plugin is and which capabilities it asks for.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::PluginError;

/// File name of the manifest inside an installed plugin directory.
pub const MANIFEST_FILE: &str = "rigel-plugin.toml";

/// The extension points a plugin can implement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A database driver (`database-driver` world).
    Database,
    /// An importer (`import-format` world).
    Importer,
    /// An authentication scheme (`auth` world).
    Auth,
    /// Script functions (`script-functions` world).
    Script,
}

impl Kind {
    /// Lower-case name used in manifests and listings.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Database => "database",
            Kind::Importer => "importer",
            Kind::Auth => "auth",
            Kind::Script => "script",
        }
    }
}

/// Filesystem access: a single scoped directory. A manifest only states the
/// access level it wants; the user chooses `dir` when granting.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FsAccess {
    /// Host directory exposed to the plugin as `.` (set by the grant, never by the manifest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    /// Writes allowed (reads always are, inside `dir`).
    #[serde(default)]
    pub write: bool,
}

/// What a plugin may touch. Everything is denied unless listed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Capabilities {
    /// Hosts the plugin may contact: `api.example.com` or `*.example.com`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<String>,
    /// Scoped directory access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<FsAccess>,
    /// Environment variable names the plugin may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Secret names the plugin may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    /// Wall-clock time.
    #[serde(default)]
    pub time: bool,
    /// Host-provided random bytes.
    #[serde(default)]
    pub random: bool,
}

impl Capabilities {
    /// Nothing requested.
    pub fn is_empty(&self) -> bool {
        self.network.is_empty()
            && self.filesystem.is_none()
            && self.env.is_empty()
            && self.secrets.is_empty()
            && !self.time
            && !self.random
    }

    /// One human-readable line per capability, for prompts and `info`.
    pub fn describe(&self) -> Vec<String> {
        let mut out = vec![];
        for h in &self.network {
            out.push(format!("network: {h}"));
        }
        if let Some(fs) = &self.filesystem {
            let mode = if fs.write { "read/write" } else { "read-only" };
            match &fs.dir {
                Some(d) => out.push(format!("filesystem: {mode} in {}", d.display())),
                None => out.push(format!("filesystem: {mode} in a directory you choose")),
            }
        }
        for e in &self.env {
            out.push(format!("env: {e}"));
        }
        for s in &self.secrets {
            out.push(format!("secret: {s}"));
        }
        if self.time {
            out.push("time".into());
        }
        if self.random {
            out.push("random".into());
        }
        out
    }

    /// The parts of `self` (a request) that `granted` does not cover.
    pub fn missing_from(&self, granted: &Capabilities) -> Capabilities {
        let diff = |a: &[String], b: &[String]| -> Vec<String> {
            a.iter().filter(|x| !b.contains(x)).cloned().collect()
        };
        let filesystem = match (&self.filesystem, &granted.filesystem) {
            (None, _) => None,
            (Some(r), None) => Some(r.clone()),
            (Some(r), Some(g)) if g.dir.is_none() || (r.write && !g.write) => Some(r.clone()),
            _ => None,
        };
        Capabilities {
            network: diff(&self.network, &granted.network),
            filesystem,
            env: diff(&self.env, &granted.env),
            secrets: diff(&self.secrets, &granted.secrets),
            time: self.time && !granted.time,
            random: self.random && !granted.random,
        }
    }

    /// `granted` limited to what `self` (the current request) still asks for.
    pub fn clamp_grant(&self, granted: &Capabilities) -> Capabilities {
        let keep = |g: &[String], r: &[String]| -> Vec<String> {
            g.iter().filter(|x| r.contains(x)).cloned().collect()
        };
        let filesystem = match (&self.filesystem, &granted.filesystem) {
            (Some(r), Some(g)) => Some(FsAccess {
                dir: g.dir.clone(),
                write: g.write && r.write,
            }),
            _ => None,
        };
        Capabilities {
            network: keep(&granted.network, &self.network),
            filesystem,
            env: keep(&granted.env, &self.env),
            secrets: keep(&granted.secrets, &self.secrets),
            time: granted.time && self.time,
            random: granted.random && self.random,
        }
    }

    /// Whether `host` is covered by the network allow-list.
    pub fn allows_host(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        self.network.iter().any(|p| {
            let p = p.to_ascii_lowercase();
            match p.strip_prefix("*.") {
                Some(suffix) => {
                    host.len() > suffix.len() + 1 && host.ends_with(&format!(".{suffix}"))
                }
                None => p == host,
            }
        })
    }
}

/// A parsed, validated `rigel-plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Unique id: lower-case letters, digits, `-` and `_`.
    pub id: String,
    /// Plugin version (`MAJOR.MINOR.PATCH[-suffix]`).
    pub version: String,
    /// One line about what it does.
    #[serde(default)]
    pub description: String,
    /// Extension points implemented.
    pub kinds: Vec<Kind>,
    /// Hex SHA-256 of the `.wasm` component.
    pub sha256: String,
    /// Capabilities requested.
    #[serde(default)]
    pub capabilities: Capabilities,
}

fn valid_ident(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphabetic() || f == '_')
        && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn valid_host_pattern(p: &str) -> bool {
    let body = p.strip_prefix("*.").unwrap_or(p);
    !body.is_empty()
        && body.len() <= 253
        && body.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

impl Manifest {
    /// Parse and validate manifest text.
    pub fn parse(text: &str) -> Result<Manifest, PluginError> {
        let m: Manifest = toml::from_str(text).map_err(|e| PluginError::Manifest(e.to_string()))?;
        m.validate()?;
        Ok(m)
    }

    /// Check every field; returns the first problem.
    pub fn validate(&self) -> Result<(), PluginError> {
        let bad = |m: String| Err(PluginError::Manifest(m));
        let id_ok = !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !id_ok {
            return bad(format!(
                "invalid id `{}`: use lower-case letters, digits, `-` and `_` (max 64)",
                self.id
            ));
        }
        let core = self.version.split(['-', '+']).next().unwrap_or("");
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() != 3
            || parts
                .iter()
                .any(|p| p.is_empty() || p.parse::<u32>().is_err())
        {
            return bad(format!(
                "invalid version `{}`: expected MAJOR.MINOR.PATCH",
                self.version
            ));
        }
        if self.kinds.len() != 1 {
            return bad(
                "`kinds` must list exactly one of database, importer, auth, script (one world per component)"
                    .into(),
            );
        }
        if self.sha256.len() != 64 || !self.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return bad(
                "`sha256` must be 64 hex characters (the SHA-256 of the .wasm file)".into(),
            );
        }
        for h in &self.capabilities.network {
            if !valid_host_pattern(h) {
                return bad(format!(
                    "invalid network host `{h}`: use `host.example.com` or `*.example.com`"
                ));
            }
        }
        for n in self
            .capabilities
            .env
            .iter()
            .chain(&self.capabilities.secrets)
        {
            if !valid_ident(n) {
                return bad(format!("invalid env/secret name `{n}`"));
            }
        }
        if let Some(fs) = &self.capabilities.filesystem
            && fs.dir.is_some()
        {
            return bad(
                "a manifest cannot choose the directory; the user does when granting".into(),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    fn text(extra: &str) -> String {
        format!(
            "id = \"my-db\"\nversion = \"1.2.3\"\nkinds = [\"database\"]\nsha256 = \"{SHA}\"\n{extra}"
        )
    }

    #[test]
    fn parses_minimal_and_full() {
        let m = Manifest::parse(&text("")).unwrap();
        assert_eq!(m.id, "my-db");
        assert!(m.capabilities.is_empty());
        let m = Manifest::parse(&text(
            "[capabilities]\nnetwork = [\"a.example.com\", \"*.b.io\"]\nenv = [\"HOME_X\"]\nsecrets=[\"TOKEN\"]\ntime = true\n[capabilities.filesystem]\nwrite = true\n",
        ))
        .unwrap();
        assert_eq!(m.capabilities.network.len(), 2);
        assert!(m.capabilities.filesystem.unwrap().write);
    }

    #[test]
    fn rejects_bad_fields() {
        let cases = [
            ("id = \"My DB\"", "invalid id"),
            ("id = \"\"", "invalid id"),
            ("version = \"1.2\"", "invalid version"),
            ("kinds = []", "exactly one"),
            ("kinds = [\"database\", \"auth\"]", "exactly one"),
            ("sha256 = \"abc\"", "sha256"),
        ];
        for (replace, expect) in cases {
            let key = replace.split(" =").next().unwrap();
            let base = text("");
            let line_start = base.find(key).unwrap();
            let line_end = base[line_start..].find('\n').unwrap() + line_start;
            let t = format!("{}{}{}", &base[..line_start], replace, &base[line_end..]);
            let err = Manifest::parse(&t).unwrap_err().to_string();
            assert!(err.contains(expect), "{replace}: {err}");
        }
        assert!(Manifest::parse(&text("[capabilities]\nnetwork=[\"http://x.com\"]\n")).is_err());
        assert!(Manifest::parse(&text("[capabilities]\nnetwork=[\"*\"]\n")).is_err());
        assert!(Manifest::parse(&text("[capabilities]\nenv=[\"A-B\"]\n")).is_err());
        assert!(Manifest::parse(&text("[capabilities.filesystem]\ndir=\"/etc\"\n")).is_err());
        assert!(Manifest::parse("not toml {{").is_err());
        assert!(
            Manifest::parse(&text("bogus = 1")).is_ok(),
            "unknown keys are tolerated"
        );
    }

    #[test]
    fn host_matching() {
        let c = Capabilities {
            network: vec!["api.example.com".into(), "*.corp.io".into()],
            ..Default::default()
        };
        assert!(c.allows_host("API.example.com"));
        assert!(c.allows_host("a.corp.io"));
        assert!(!c.allows_host("corp.io"));
        assert!(!c.allows_host("evil-corp.io"));
        assert!(!c.allows_host("example.com"));
    }

    #[test]
    fn missing_and_clamp() {
        let req = Capabilities {
            network: vec!["a.io".into(), "b.io".into()],
            time: true,
            filesystem: Some(FsAccess {
                dir: None,
                write: true,
            }),
            ..Default::default()
        };
        let granted = Capabilities {
            network: vec!["a.io".into(), "old.io".into()],
            filesystem: Some(FsAccess {
                dir: Some("/x".into()),
                write: false,
            }),
            ..Default::default()
        };
        let missing = req.missing_from(&granted);
        assert_eq!(missing.network, vec!["b.io".to_string()]);
        assert!(missing.time && missing.filesystem.is_some());
        let clamped = req.clamp_grant(&granted);
        assert_eq!(clamped.network, vec!["a.io".to_string()]);
        assert!(!clamped.filesystem.unwrap().write);
    }
}
