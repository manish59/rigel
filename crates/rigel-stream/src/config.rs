//! Kafka connection profile (`kafka/*.kafka.toml`) and its mapping to librdkafka settings.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rdkafka::ClientConfig;
use serde::{Deserialize, Serialize};

use crate::registry::RegistryConfig;

/// SASL mechanisms supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaslMechanism {
    /// Username and password in the clear (use with TLS).
    #[serde(rename = "PLAIN")]
    Plain,
    /// SCRAM with SHA-256.
    #[serde(rename = "SCRAM-SHA-256")]
    ScramSha256,
    /// SCRAM with SHA-512.
    #[serde(rename = "SCRAM-SHA-512")]
    ScramSha512,
    /// OAuth bearer token (also carries AWS MSK IAM).
    #[serde(rename = "OAUTHBEARER")]
    OAuthBearer,
}

impl SaslMechanism {
    /// The librdkafka `sasl.mechanism` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "PLAIN",
            Self::ScramSha256 => "SCRAM-SHA-256",
            Self::ScramSha512 => "SCRAM-SHA-512",
            Self::OAuthBearer => "OAUTHBEARER",
        }
    }
}

impl std::str::FromStr for SaslMechanism {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_uppercase().as_str() {
            "PLAIN" => Ok(Self::Plain),
            "SCRAM-SHA-256" | "SCRAM256" => Ok(Self::ScramSha256),
            "SCRAM-SHA-512" | "SCRAM512" => Ok(Self::ScramSha512),
            "OAUTHBEARER" | "OAUTH" => Ok(Self::OAuthBearer),
            other => bail!(
                "unknown SASL mechanism `{other}` (PLAIN, SCRAM-SHA-256, SCRAM-SHA-512, OAUTHBEARER)"
            ),
        }
    }
}

/// SASL settings. Secrets may come from environment variables (`*_env`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SaslConfig {
    /// Mechanism.
    pub mechanism: Option<SaslMechanism>,
    /// Username (PLAIN / SCRAM).
    #[serde(default)]
    pub username: Option<String>,
    /// Password (prefer `password_env`).
    #[serde(default)]
    pub password: Option<String>,
    /// Environment variable holding the password.
    #[serde(default)]
    pub password_env: Option<String>,
    /// Static OAuth bearer token.
    #[serde(default)]
    pub oauth_token: Option<String>,
    /// Environment variable holding the OAuth token.
    #[serde(default)]
    pub oauth_token_env: Option<String>,
    /// Command (run via `sh -c`) printing a fresh token on stdout; re-run on refresh.
    #[serde(default)]
    pub oauth_token_command: Option<String>,
    /// AWS region: use AWS MSK IAM (credentials from `AWS_*` environment variables).
    #[serde(default)]
    pub aws_msk_iam_region: Option<String>,
}

/// TLS settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TlsConfig {
    /// Enable TLS.
    #[serde(default)]
    pub enabled: bool,
    /// CA bundle (PEM).
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
    /// Client certificate (PEM) for mTLS.
    #[serde(default)]
    pub cert_file: Option<PathBuf>,
    /// Client private key (PEM).
    #[serde(default)]
    pub key_file: Option<PathBuf>,
    /// Private key password.
    #[serde(default)]
    pub key_password: Option<String>,
    /// Skip server certificate verification (insecure).
    #[serde(default)]
    pub insecure_skip_verify: bool,
}

/// A saved Kafka connection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KafkaProfile {
    /// Bootstrap servers, `host:port[,host:port]`.
    #[serde(default)]
    pub brokers: String,
    /// `client.id` (default `rigel`).
    #[serde(default)]
    pub client_id: Option<String>,
    /// SASL settings.
    #[serde(default)]
    pub sasl: Option<SaslConfig>,
    /// TLS settings.
    #[serde(default)]
    pub tls: Option<TlsConfig>,
    /// Schema Registry.
    #[serde(default)]
    pub registry: Option<RegistryConfig>,
    /// Raw librdkafka properties, applied last.
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

impl KafkaProfile {
    /// Parses a profile from TOML.
    pub fn from_toml(text: &str) -> Result<Self> {
        toml::from_str(text).context("invalid Kafka profile")
    }

    /// Loads `path`.
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_toml(&text).with_context(|| path.display().to_string())
    }

    /// Finds a profile by path, or by name under `<dir>/kafka/<name>.kafka.toml`.
    pub fn resolve(name_or_path: &str, dir: &Path) -> Result<Self> {
        let direct = Path::new(name_or_path);
        if direct.is_file() {
            return Self::load(direct);
        }
        let named = dir.join("kafka").join(format!("{name_or_path}.kafka.toml"));
        if named.is_file() {
            return Self::load(&named);
        }
        bail!(
            "no Kafka profile `{name_or_path}` (looked for the path and {})",
            named.display()
        )
    }

    /// The effective security protocol.
    pub fn security_protocol(&self) -> &'static str {
        let tls = self.tls.as_ref().is_some_and(|t| t.enabled);
        let sasl = self.sasl.as_ref().is_some_and(|s| s.mechanism.is_some());
        match (tls, sasl) {
            (true, true) => "SASL_SSL",
            (true, false) => "SSL",
            (false, true) => "SASL_PLAINTEXT",
            (false, false) => "PLAINTEXT",
        }
    }

    /// Builds the librdkafka config and the OAuth token provider (if any).
    pub fn to_client_config(&self) -> Result<(ClientConfig, Option<Arc<dyn TokenProvider>>)> {
        if self.brokers.trim().is_empty() {
            bail!("no brokers configured");
        }
        let mut c = ClientConfig::new();
        c.set("bootstrap.servers", &self.brokers);
        c.set("client.id", self.client_id.as_deref().unwrap_or("rigel"));
        c.set("security.protocol", self.security_protocol());
        let mut provider: Option<Arc<dyn TokenProvider>> = None;
        if let Some(s) = &self.sasl
            && let Some(mech) = s.mechanism
        {
            c.set("sasl.mechanism", mech.as_str());
            match mech {
                SaslMechanism::Plain | SaslMechanism::ScramSha256 | SaslMechanism::ScramSha512 => {
                    let user = s
                        .username
                        .as_deref()
                        .context("SASL username is required for PLAIN/SCRAM")?;
                    let pw = secret(&s.password, &s.password_env)?
                        .context("SASL password is required for PLAIN/SCRAM")?;
                    c.set("sasl.username", user);
                    c.set("sasl.password", pw);
                }
                SaslMechanism::OAuthBearer => {
                    provider = Some(if let Some(region) = &s.aws_msk_iam_region {
                        Arc::new(crate::msk_iam::MskIamProvider::from_env(region)?)
                    } else if let Some(cmd) = &s.oauth_token_command {
                        Arc::new(CommandToken(cmd.clone()))
                    } else if let Some(t) = secret(&s.oauth_token, &s.oauth_token_env)? {
                        Arc::new(StaticToken(t))
                    } else {
                        bail!(
                            "OAUTHBEARER needs oauth_token, oauth_token_env, oauth_token_command or aws_msk_iam_region"
                        );
                    });
                }
            }
        }
        if let Some(t) = &self.tls
            && t.enabled
        {
            if let Some(p) = &t.ca_file {
                c.set("ssl.ca.location", p.to_string_lossy());
            }
            if let Some(p) = &t.cert_file {
                c.set("ssl.certificate.location", p.to_string_lossy());
            }
            if let Some(p) = &t.key_file {
                c.set("ssl.key.location", p.to_string_lossy());
            }
            if let Some(p) = &t.key_password {
                c.set("ssl.key.password", p);
            }
            if t.insecure_skip_verify {
                c.set("enable.ssl.certificate.verification", "false");
            }
        }
        for (k, v) in &self.properties {
            c.set(k, v);
        }
        Ok((c, provider))
    }
}

fn secret(value: &Option<String>, env: &Option<String>) -> Result<Option<String>> {
    if let Some(v) = value {
        return Ok(Some(v.clone()));
    }
    if let Some(name) = env {
        return match std::env::var(name) {
            Ok(v) => Ok(Some(v)),
            Err(_) => bail!("environment variable {name} is not set"),
        };
    }
    Ok(None)
}

/// An OAuth bearer token with its expiry.
#[derive(Debug, Clone)]
pub struct OAuthTokenData {
    /// Token value.
    pub token: String,
    /// Principal name.
    pub principal: String,
    /// Expiry as epoch milliseconds.
    pub expires_at_ms: i64,
}

/// Supplies OAUTHBEARER tokens; librdkafka asks again shortly before expiry.
/// AWS MSK IAM is one implementation; others (OIDC client credentials, ...) can be added.
pub trait TokenProvider: Send + Sync {
    /// Produces a fresh token.
    fn token(&self) -> Result<OAuthTokenData>;
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

struct StaticToken(String);

impl TokenProvider for StaticToken {
    fn token(&self) -> Result<OAuthTokenData> {
        Ok(OAuthTokenData {
            token: self.0.clone(),
            principal: "rigel".into(),
            expires_at_ms: now_ms() + 3_600_000,
        })
    }
}

struct CommandToken(String);

impl TokenProvider for CommandToken {
    fn token(&self) -> Result<OAuthTokenData> {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&self.0)
            .output()
            .context("running oauth_token_command")?;
        if !out.status.success() {
            bail!("oauth_token_command failed with {}", out.status);
        }
        let token = String::from_utf8(out.stdout)
            .context("oauth_token_command output is not UTF-8")?
            .trim()
            .to_string();
        if token.is_empty() {
            bail!("oauth_token_command printed no token");
        }
        Ok(OAuthTokenData {
            token,
            principal: "rigel".into(),
            expires_at_ms: now_ms() + 600_000,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_profile() {
        let p = KafkaProfile::from_toml(
            r#"
brokers = "a:9092,b:9092"
[sasl]
mechanism = "SCRAM-SHA-512"
username = "u"
password = "p"
[tls]
enabled = true
ca_file = "/ca.pem"
[registry]
url = "http://r:8081"
username = "k"
[properties]
"fetch.min.bytes" = "1"
"#,
        )
        .unwrap();
        assert_eq!(p.security_protocol(), "SASL_SSL");
        let (c, tp) = p.to_client_config().unwrap();
        assert!(tp.is_none());
        assert_eq!(c.get("sasl.mechanism"), Some("SCRAM-SHA-512"));
        assert_eq!(c.get("ssl.ca.location"), Some("/ca.pem"));
        assert_eq!(c.get("fetch.min.bytes"), Some("1"));
        assert_eq!(c.get("security.protocol"), Some("SASL_SSL"));
        assert_eq!(p.registry.unwrap().url, "http://r:8081");
    }

    #[test]
    fn protocol_matrix() {
        let mut p = KafkaProfile {
            brokers: "x:1".into(),
            ..Default::default()
        };
        assert_eq!(p.security_protocol(), "PLAINTEXT");
        p.tls = Some(TlsConfig {
            enabled: true,
            ..Default::default()
        });
        assert_eq!(p.security_protocol(), "SSL");
        p.tls = None;
        p.sasl = Some(SaslConfig {
            mechanism: Some(SaslMechanism::Plain),
            ..Default::default()
        });
        assert_eq!(p.security_protocol(), "SASL_PLAINTEXT");
    }

    #[test]
    fn plain_requires_credentials() {
        let p = KafkaProfile {
            brokers: "x:1".into(),
            sasl: Some(SaslConfig {
                mechanism: Some(SaslMechanism::Plain),
                username: Some("u".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(p.to_client_config().is_err());
    }

    #[test]
    fn oauth_needs_a_token_source() {
        let mut p = KafkaProfile {
            brokers: "x:1".into(),
            sasl: Some(SaslConfig {
                mechanism: Some(SaslMechanism::OAuthBearer),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(p.to_client_config().is_err());
        p.sasl.as_mut().unwrap().oauth_token = Some("abc".into());
        let (_, tp) = p.to_client_config().unwrap();
        assert_eq!(tp.unwrap().token().unwrap().token, "abc");
    }

    #[test]
    fn command_token_provider() {
        let t = CommandToken("echo tok123".into()).token().unwrap();
        assert_eq!(t.token, "tok123");
        assert!(CommandToken("true".into()).token().is_err());
    }

    #[test]
    fn mechanism_parsing() {
        assert_eq!(
            "scram-sha-256".parse::<SaslMechanism>().unwrap(),
            SaslMechanism::ScramSha256
        );
        assert!("bogus".parse::<SaslMechanism>().is_err());
    }

    #[test]
    fn resolves_named_profile() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("kafka")).unwrap();
        std::fs::write(
            d.path().join("kafka/dev.kafka.toml"),
            "brokers = \"h:9092\"",
        )
        .unwrap();
        assert_eq!(
            KafkaProfile::resolve("dev", d.path()).unwrap().brokers,
            "h:9092"
        );
        assert!(KafkaProfile::resolve("nope", d.path()).is_err());
    }
}
