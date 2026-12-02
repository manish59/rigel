//! Server configuration. Secrets come from the environment or a `*_FILE` path
//! and are never printed (`Debug` redacts them).

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;

/// A value that must never appear in logs.
#[derive(Clone)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

/// Runtime configuration.
#[derive(Clone)]
pub struct Config {
    /// Listen address.
    pub bind: SocketAddr,
    /// Postgres connection URL (secret: contains the password).
    pub database_url: Secret,
    /// 32-byte key used to encrypt stored IdP client secrets.
    pub secret_key: [u8; 32],
    /// Externally visible base URL (used for the OIDC redirect URI).
    pub public_url: String,
    /// Mark cookies `Secure` (disable only for plain-http local development).
    pub cookie_secure: bool,
    /// Allow open self-service signup (the very first user is always allowed).
    pub allow_signup: bool,
    /// Absolute session lifetime.
    pub session_ttl: Duration,
    /// Session idle timeout.
    pub session_idle: Duration,
    /// Origins allowed by CORS; empty (the default) disables CORS entirely.
    pub cors_origins: Vec<String>,
    /// Trust `X-Forwarded-For` (only behind a reverse proxy you control).
    pub trust_proxy: bool,
    /// Maximum failed login attempts per key within `login_window`.
    pub login_max_attempts: u32,
    /// Login rate-limit window.
    pub login_window: Duration,
    /// Development/test only: allow an `http` IdP on loopback (all its endpoints must
    /// then share the issuer's origin). Never enable in production.
    pub allow_insecure_idp: bool,
    /// Optional owner-role connection used only to run migrations; lets the runtime
    /// role (`database_url`) be least-privilege (no DDL, no audit-log rewrite).
    pub migrate_database_url: Option<Secret>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("bind", &self.bind)
            .field("database_url", &self.database_url)
            .field("secret_key", &"[redacted]")
            .field("public_url", &self.public_url)
            .field("cookie_secure", &self.cookie_secure)
            .field("allow_signup", &self.allow_signup)
            .finish_non_exhaustive()
    }
}

impl Config {
    /// Defaults suitable for tests.
    pub fn for_tests(database_url: &str) -> Self {
        Config {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            database_url: Secret(database_url.into()),
            secret_key: [7u8; 32],
            public_url: "http://rigel.test".into(),
            cookie_secure: false,
            allow_signup: true,
            session_ttl: Duration::from_secs(8 * 3600),
            session_idle: Duration::from_secs(2 * 3600),
            cors_origins: vec![],
            trust_proxy: false,
            login_max_attempts: 5,
            login_window: Duration::from_secs(900),
            allow_insecure_idp: true,
            migrate_database_url: None,
        }
    }

    /// Read configuration from the environment (`RIGEL_*`, each with optional `_FILE`).
    pub fn from_env() -> Result<Self> {
        let database_url = req("RIGEL_DATABASE_URL")?;
        let secret_key = decode_key(&req("RIGEL_SECRET_KEY")?)?;
        let public_url = var("RIGEL_PUBLIC_URL")?.unwrap_or_else(|| "http://localhost:8080".into());
        let cookie_secure = flag("RIGEL_COOKIE_SECURE", public_url.starts_with("https://"))?;
        Ok(Config {
            bind: var("RIGEL_BIND")?
                .unwrap_or_else(|| "0.0.0.0:8080".into())
                .parse()
                .context("RIGEL_BIND")?,
            database_url: Secret(database_url),
            secret_key,
            public_url,
            cookie_secure,
            allow_signup: flag("RIGEL_ALLOW_SIGNUP", false)?,
            session_ttl: Duration::from_secs(num("RIGEL_SESSION_TTL_SECS", 8 * 3600)?),
            session_idle: Duration::from_secs(num("RIGEL_SESSION_IDLE_SECS", 2 * 3600)?),
            cors_origins: var("RIGEL_CORS_ORIGINS")?
                .map(|s| {
                    s.split(',')
                        .map(|o| o.trim().to_string())
                        .filter(|o| !o.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            trust_proxy: flag("RIGEL_TRUST_PROXY", false)?,
            login_max_attempts: u32::try_from(num("RIGEL_LOGIN_MAX_ATTEMPTS", 5)?)
                .context("RIGEL_LOGIN_MAX_ATTEMPTS")?,
            login_window: Duration::from_secs(num("RIGEL_LOGIN_WINDOW_SECS", 900)?),
            allow_insecure_idp: flag("RIGEL_ALLOW_INSECURE_IDP", false)?,
            migrate_database_url: var("RIGEL_MIGRATE_DATABASE_URL")?.map(Secret),
        })
    }
}

/// Decode a base64 (std or url-safe) 32-byte key.
pub fn decode_key(s: &str) -> Result<[u8; 32]> {
    let s = s.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(s)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s))
        .context("RIGEL_SECRET_KEY must be base64")?;
    match <[u8; 32]>::try_from(bytes.as_slice()) {
        Ok(k) => Ok(k),
        Err(_) => {
            bail!("RIGEL_SECRET_KEY must decode to exactly 32 bytes (try: openssl rand -base64 32)")
        }
    }
}

fn var(name: &str) -> Result<Option<String>> {
    if let Ok(path) = std::env::var(format!("{name}_FILE")) {
        let s = std::fs::read_to_string(&path).with_context(|| format!("reading {name}_FILE"))?;
        return Ok(Some(s.trim().to_string()));
    }
    Ok(std::env::var(name).ok())
}

fn req(name: &str) -> Result<String> {
    var(name)?.with_context(|| format!("{name} (or {name}_FILE) is required"))
}

fn flag(name: &str, default: bool) -> Result<bool> {
    match var(name)? {
        None => Ok(default),
        Some(v) => match v.as_str() {
            "1" | "true" | "yes" => Ok(true),
            "0" | "false" | "no" => Ok(false),
            _ => bail!("{name} must be true or false"),
        },
    }
}

fn num(name: &str, default: u64) -> Result<u64> {
    match var(name)? {
        None => Ok(default),
        Some(v) => v.parse().with_context(|| name.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_redacted_in_debug() {
        let c = Config::for_tests("postgres://u:hunter2@h/db");
        let s = format!("{c:?}");
        assert!(!s.contains("hunter2"));
        assert!(!s.contains("7, 7"));
    }

    #[test]
    fn key_must_be_32_bytes() {
        assert!(decode_key("AAAA").is_err());
        let k = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        assert_eq!(decode_key(&k).unwrap(), [1u8; 32]);
    }
}
