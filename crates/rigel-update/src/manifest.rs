//! The release manifest `latest-<channel>.json` (schema 1, ADR 0018).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::UpdateError;
use crate::version::Version;

/// The only manifest schema this build understands.
pub const SCHEMA: u32 = 1;

/// Largest manifest accepted, in bytes.
pub const MAX_MANIFEST_BYTES: usize = 1 << 20;

/// A release channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    /// Tagged releases without a pre-release suffix.
    #[default]
    Stable,
    /// Pre-releases and early builds.
    Beta,
}

impl Channel {
    /// Every channel, in display order.
    pub const ALL: [Channel; 2] = [Channel::Stable, Channel::Beta];

    /// Lowercase name (`stable`, `beta`).
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
        }
    }

    /// Manifest file name for this channel.
    pub fn manifest_file(self) -> String {
        format!("latest-{}.json", self.as_str())
    }
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Channel {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Channel::Stable),
            "beta" => Ok(Channel::Beta),
            other => Err(format!("unknown channel {other:?} (stable or beta)")),
        }
    }
}

/// What kind of file an asset is (decides how it is applied).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssetKind {
    /// macOS disk image holding `Rigel.app`.
    #[serde(rename = "dmg")]
    Dmg,
    /// Windows installer.
    #[serde(rename = "msi")]
    Msi,
    /// Linux AppImage (the file is the program).
    #[serde(rename = "appimage")]
    AppImage,
    /// Gzip tarball with the binary inside one top-level folder.
    #[serde(rename = "tar.gz")]
    TarGz,
    /// Zip archive with the binary inside one top-level folder (Windows).
    #[serde(rename = "zip")]
    Zip,
}

/// One downloadable file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    /// Download URL (https).
    pub url: String,
    /// Lowercase hex SHA-256 of the file.
    pub sha256: String,
    /// Exact size in bytes.
    pub size: u64,
    /// File kind.
    pub kind: AssetKind,
}

/// The signed release manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Format version; must equal [`SCHEMA`].
    pub schema: u32,
    /// Channel this manifest describes.
    pub channel: Channel,
    /// Release version (semver).
    pub version: String,
    /// Publication time, RFC 3339.
    pub pub_date: String,
    /// Release notes, Markdown.
    #[serde(default)]
    pub notes: String,
    /// Versions older than this must update (shown as a required update).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_supported: Option<String>,
    /// Files by target key (`desktop-macos-aarch64`, `cli-linux-x86_64`, ...).
    pub assets: BTreeMap<String, Asset>,
}

#[derive(Deserialize)]
struct SchemaOnly {
    schema: u32,
}

impl Manifest {
    /// Parse and validate manifest bytes. Call only after the signature was verified.
    pub fn parse(bytes: &[u8]) -> Result<Self, UpdateError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(UpdateError::Manifest("manifest is too large".into()));
        }
        let head: SchemaOnly = serde_json::from_slice(bytes)
            .map_err(|e| UpdateError::Manifest(format!("not a manifest: {e}")))?;
        if head.schema != SCHEMA {
            return Err(UpdateError::Schema(head.schema));
        }
        let m: Manifest = serde_json::from_slice(bytes)
            .map_err(|e| UpdateError::Manifest(format!("invalid manifest: {e}")))?;
        m.validate()?;
        Ok(m)
    }

    /// Check every field that the update path relies on.
    pub fn validate(&self) -> Result<(), UpdateError> {
        let bad = |m: String| Err(UpdateError::Manifest(m));
        if self.version.parse::<Version>().is_err() {
            return bad(format!("bad version {:?}", self.version));
        }
        if let Some(min) = &self.min_supported
            && min.parse::<Version>().is_err()
        {
            return bad(format!("bad min_supported {min:?}"));
        }
        for (key, a) in &self.assets {
            if a.sha256.len() != 64 || !a.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return bad(format!("{key}: sha256 must be 64 hex digits"));
            }
            if a.size == 0 {
                return bad(format!("{key}: size must be positive"));
            }
            if url::Url::parse(&a.url).is_err() {
                return bad(format!("{key}: bad url"));
            }
        }
        Ok(())
    }

    /// The parsed version (validated by [`Manifest::parse`]).
    pub fn version(&self) -> Result<Version, UpdateError> {
        self.version
            .parse()
            .map_err(|e: crate::version::VersionError| UpdateError::Manifest(e.to_string()))
    }

    /// Canonical bytes to sign: pretty JSON with a trailing newline.
    pub fn to_bytes(&self) -> Result<Vec<u8>, UpdateError> {
        let mut v =
            serde_json::to_vec_pretty(self).map_err(|e| UpdateError::Manifest(e.to_string()))?;
        v.push(b'\n');
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Manifest {
        let mut assets = BTreeMap::new();
        assets.insert(
            "desktop-macos-aarch64".into(),
            Asset {
                url: "https://example.com/r.dmg".into(),
                sha256: "a".repeat(64),
                size: 10,
                kind: AssetKind::Dmg,
            },
        );
        Manifest {
            schema: SCHEMA,
            channel: Channel::Stable,
            version: "1.2.3".into(),
            pub_date: "2026-12-01T00:00:00Z".into(),
            notes: "## New\n- things".into(),
            min_supported: None,
            assets,
        }
    }

    #[test]
    fn round_trip_and_kinds() {
        let m = sample();
        let b = m.to_bytes().unwrap();
        assert!(String::from_utf8_lossy(&b).contains("\"dmg\""));
        assert_eq!(Manifest::parse(&b).unwrap(), m);
    }

    #[test]
    fn unknown_schema_is_rejected_even_if_shape_differs() {
        let e = Manifest::parse(br#"{"schema": 2, "whatever": true}"#).unwrap_err();
        assert!(matches!(e, UpdateError::Schema(2)), "{e}");
    }

    #[test]
    fn unknown_fields_are_ignored_within_schema_1() {
        let mut v: serde_json::Value =
            serde_json::from_slice(&sample().to_bytes().unwrap()).unwrap();
        v["future"] = serde_json::json!(1);
        assert!(Manifest::parse(&serde_json::to_vec(&v).unwrap()).is_ok());
    }

    #[test]
    fn invalid_fields_are_rejected() {
        let mut m = sample();
        m.version = "latest".into();
        assert!(m.validate().is_err());
        let mut m = sample();
        if let Some(a) = m.assets.values_mut().next() {
            a.sha256 = "xyz".into();
        }
        assert!(m.validate().is_err());
        let mut m = sample();
        if let Some(a) = m.assets.values_mut().next() {
            a.size = 0;
        }
        assert!(m.validate().is_err());
    }

    #[test]
    fn channel_names() {
        assert_eq!("Beta".parse::<Channel>().unwrap(), Channel::Beta);
        assert!("nightly".parse::<Channel>().is_err());
        assert_eq!(Channel::Stable.manifest_file(), "latest-stable.json");
    }
}
