//! Cloud credential helpers shared by the queue clients and external-secret providers:
//! AWS credentials (environment or shared credentials file) and Google service-account
//! JWT assertions.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rigel_model::{JwtAlgorithm, JwtAuth};
use serde::Deserialize;
use serde_json::{Value, json};

const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

/// Static AWS credentials. `Debug` never prints the secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    /// Access key id.
    pub access_key: String,
    /// Secret access key.
    pub secret_key: String,
    /// Session token (temporary credentials).
    pub session_token: Option<String>,
}

impl std::fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key", &self.access_key)
            .field("secret_key", &"***")
            .field("session_token", &self.session_token.as_ref().map(|_| "***"))
            .finish()
    }
}

impl AwsCredentials {
    /// `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, optional `AWS_SESSION_TOKEN`.
    pub fn from_env() -> Result<Self> {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        match (get("AWS_ACCESS_KEY_ID"), get("AWS_SECRET_ACCESS_KEY")) {
            (Some(access_key), Some(secret_key)) => Ok(Self {
                access_key,
                secret_key,
                session_token: get("AWS_SESSION_TOKEN"),
            }),
            _ => bail!("AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY are not set"),
        }
    }

    /// A profile from a shared credentials file (`~/.aws/credentials` or
    /// `AWS_SHARED_CREDENTIALS_FILE`). Static keys only; role assumption and SSO are not
    /// supported.
    pub fn from_profile(profile: &str, file: Option<&Path>) -> Result<Self> {
        let path = match file {
            Some(p) => p.to_path_buf(),
            None => default_credentials_file()?,
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        parse_profile(&text, profile)
            .with_context(|| format!("profile `{profile}` in {}", path.display()))
    }

    /// Environment first (unless a profile is named), then the profile named by
    /// `AWS_PROFILE` (default `default`).
    pub fn resolve(profile: Option<&str>) -> Result<Self> {
        if profile.is_none()
            && let Ok(c) = Self::from_env()
        {
            return Ok(c);
        }
        let name = profile
            .map(str::to_owned)
            .or_else(|| std::env::var("AWS_PROFILE").ok())
            .unwrap_or_else(|| "default".into());
        Self::from_profile(&name, None)
    }
}

/// The region from `AWS_REGION` / `AWS_DEFAULT_REGION`.
pub fn region_from_env() -> Option<String> {
    ["AWS_REGION", "AWS_DEFAULT_REGION"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

fn default_credentials_file() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("AWS_SHARED_CREDENTIALS_FILE") {
        return Ok(p.into());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .context("cannot find the home directory for ~/.aws/credentials")?;
    Ok(PathBuf::from(home).join(".aws").join("credentials"))
}

pub fn parse_profile(text: &str, profile: &str) -> Result<AwsCredentials> {
    let (mut in_profile, mut found) = (false, false);
    let (mut ak, mut sk, mut st) = (None, None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(h) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let h = h.trim();
            in_profile = h == profile || h.strip_prefix("profile ").map(str::trim) == Some(profile);
            found |= in_profile;
            continue;
        }
        if !in_profile {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim().to_owned();
            match k.trim().to_ascii_lowercase().as_str() {
                "aws_access_key_id" => ak = Some(v),
                "aws_secret_access_key" => sk = Some(v),
                "aws_session_token" => st = Some(v),
                _ => {}
            }
        }
    }
    if !found {
        bail!("profile not found");
    }
    match (ak, sk) {
        (Some(access_key), Some(secret_key)) => Ok(AwsCredentials {
            access_key,
            secret_key,
            session_token: st,
        }),
        _ => bail!("profile has no static aws_access_key_id / aws_secret_access_key"),
    }
}

/// A service-account key file (the JSON downloaded from Google Cloud). `Debug` hides the key.
#[derive(Clone, Deserialize)]
pub struct ServiceAccount {
    /// `client_email`, used as `iss`.
    pub client_email: String,
    /// PEM private key.
    pub private_key: String,
    /// Key id, sent as the JWT `kid`.
    #[serde(default)]
    pub private_key_id: Option<String>,
    /// Token endpoint (also the JWT `aud`).
    #[serde(default)]
    pub token_uri: Option<String>,
    /// Project id, when present in the key file.
    #[serde(default)]
    pub project_id: Option<String>,
}

impl std::fmt::Debug for ServiceAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceAccount")
            .field("client_email", &self.client_email)
            .field("private_key", &"***")
            .field("private_key_id", &self.private_key_id)
            .field("token_uri", &self.token_uri)
            .finish()
    }
}

impl ServiceAccount {
    /// Parse a key file's JSON.
    pub fn from_json(s: &str) -> Result<Self> {
        serde_json::from_str(s).context("parsing service account JSON")
    }

    /// Read a key file (or the file named by `GOOGLE_APPLICATION_CREDENTIALS`).
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let s =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_json(&s)
    }

    pub fn token_uri(&self) -> &str {
        self.token_uri.as_deref().unwrap_or(DEFAULT_TOKEN_URI)
    }

    /// The JWT assertion claims for `scope` as of `now_secs`: `iss`, `scope`, `aud`, `iat`, `exp` (+1 h).
    pub fn claims(&self, scope: &str, now_secs: u64) -> Value {
        json!({
            "iss": self.client_email,
            "scope": scope,
            "aud": self.token_uri(),
            "iat": now_secs,
            "exp": now_secs + 3600,
        })
    }

    /// The signed RS256 assertion for `scope` as of `now_secs`.
    pub fn assertion(&self, scope: &str, now_secs: u64) -> Result<String> {
        let header = self
            .private_key_id
            .as_ref()
            .map(|k| json!({"kid": k}).to_string())
            .unwrap_or_default();
        super::jwt::encode(&JwtAuth {
            algorithm: JwtAlgorithm::RS256,
            secret: self.private_key.clone(),
            header,
            payload: self.claims(scope, now_secs).to_string(),
            ..Default::default()
        })
        .map_err(|e| anyhow::anyhow!("signing service account JWT: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_debug_hides_secrets() {
        let c = AwsCredentials {
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI".into(),
            session_token: Some("tok-secret".into()),
        };
        let d = format!("{c:?}");
        assert!(!d.contains("wJalr") && !d.contains("tok-secret"), "{d}");
        assert!(d.contains("AKIDEXAMPLE"));
    }

    #[test]
    fn parses_shared_credentials_profiles() {
        let t = "[default]\naws_access_key_id = A1\naws_secret_access_key = S1\n\n# c\n[profile dev]\naws_access_key_id=A2\naws_secret_access_key=S2\naws_session_token=T2\n[sso]\nsso_start_url = x\n";
        let d = parse_profile(t, "default").unwrap();
        assert_eq!(
            (d.access_key.as_str(), d.session_token.as_deref()),
            ("A1", None)
        );
        let dev = parse_profile(t, "dev").unwrap();
        assert_eq!(dev.secret_key, "S2");
        assert_eq!(dev.session_token.as_deref(), Some("T2"));
        assert!(parse_profile(t, "sso").is_err());
        assert!(parse_profile(t, "nope").is_err());
    }

    #[test]
    fn reads_profile_from_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("credentials");
        std::fs::write(&p, "[work]\naws_access_key_id=K\naws_secret_access_key=V\n").unwrap();
        let c = AwsCredentials::from_profile("work", Some(&p)).unwrap();
        assert_eq!(c.access_key, "K");
    }

    #[test]
    fn service_account_claims_use_the_given_scope() {
        let sa = ServiceAccount {
            client_email: "svc@p.iam".into(),
            private_key: String::new(),
            private_key_id: None,
            token_uri: None,
            project_id: None,
        };
        let c = sa.claims("https://www.googleapis.com/auth/cloud-platform", 100);
        assert_eq!(c["scope"], "https://www.googleapis.com/auth/cloud-platform");
        assert_eq!(c["aud"], DEFAULT_TOKEN_URI);
        assert_eq!(c["exp"], 3700);
    }
}
