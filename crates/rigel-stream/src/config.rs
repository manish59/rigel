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
#[derive(Clone, Default, Serialize, Deserialize)]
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
#[derive(Clone, Default, Serialize, Deserialize)]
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
#[derive(Clone, Default, Serialize, Deserialize)]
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

/// Placeholder printed instead of a secret in `Debug` output.
pub(crate) const REDACTED: &str = "<redacted>";

pub(crate) fn redact<T>(v: &Option<T>) -> Option<&'static str> {
    v.as_ref().map(|_| REDACTED)
}

impl std::fmt::Debug for SaslConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaslConfig")
            .field("mechanism", &self.mechanism)
            .field("username", &self.username)
            .field("password", &redact(&self.password))
            .field("password_env", &self.password_env)
            .field("oauth_token", &redact(&self.oauth_token))
            .field("oauth_token_env", &self.oauth_token_env)
            .field("oauth_token_command", &self.oauth_token_command)
            .field("aws_msk_iam_region", &self.aws_msk_iam_region)
            .finish()
    }
}

impl std::fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsConfig")
            .field("enabled", &self.enabled)
            .field("ca_file", &self.ca_file)
            .field("cert_file", &self.cert_file)
            .field("key_file", &self.key_file)
            .field("key_password", &redact(&self.key_password))
            .field("insecure_skip_verify", &self.insecure_skip_verify)
            .finish()
    }
}

impl std::fmt::Debug for KafkaProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Raw properties may carry secrets (`sasl.password`, ...): show names only.
        let props: Vec<&String> = self.properties.keys().collect();
        f.debug_struct("KafkaProfile")
            .field("brokers", &self.brokers)
            .field("client_id", &self.client_id)
            .field("sasl", &self.sasl)
            .field("tls", &self.tls)
            .field("registry", &self.registry)
            .field("properties", &props)
            .finish()
    }
}

/// What the caller allows a (possibly shared, untrusted) profile to do.
/// Everything is off by default.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProfileTrust {
    /// Allow `sasl.oauth_token_command` to run a shell command.
    pub allow_token_command: bool,
    /// Allow `[properties]` to turn off TLS certificate / hostname verification.
    pub allow_insecure_properties: bool,
}

/// librdkafka properties that load code or run programs: never accepted from a profile.
const DENIED_PROPERTIES: &[&str] = &[
    "plugin.library.paths",
    "ssl.engine.location",
    "ssl.engine.id",
    "ssl_engine_callback_data",
    "sasl.kerberos.kinit.cmd",
];

/// Properties that weaken TLS: accepted only with `ProfileTrust::allow_insecure_properties`.
const INSECURE_PROPERTIES: &[&str] = &[
    "enable.ssl.certificate.verification",
    "ssl.endpoint.identification.algorithm",
];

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
        // MSK IAM sends signed tokens: never over cleartext.
        let iam = self
            .sasl
            .as_ref()
            .is_some_and(|s| s.aws_msk_iam_region.is_some());
        let tls = iam || self.tls.as_ref().is_some_and(|t| t.enabled);
        let sasl = self.sasl.as_ref().is_some_and(|s| s.mechanism.is_some());
        match (tls, sasl) {
            (true, true) => "SASL_SSL",
            (true, false) => "SSL",
            (false, true) => "SASL_PLAINTEXT",
            (false, false) => "PLAINTEXT",
        }
    }

    /// Human-readable security warnings (cleartext credentials and the like).
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        let tls = self.security_protocol().contains("SSL");
        if let Some(s) = &self.sasl
            && !tls
            && matches!(
                s.mechanism,
                Some(
                    SaslMechanism::Plain | SaslMechanism::ScramSha256 | SaslMechanism::ScramSha512
                )
            )
        {
            w.push("SASL credentials are sent without TLS (SASL_PLAINTEXT): add --tls".to_string());
        }
        if let Some(r) = &self.registry {
            let has_creds = r.username.is_some()
                || r.password.is_some()
                || r.bearer_token.is_some()
                || r.bearer_token_env.is_some();
            if has_creds
                && r.url
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("http://")
            {
                w.push("Schema Registry credentials are sent over http://: use https".to_string());
            }
        }
        w
    }

    /// Builds the librdkafka config and the OAuth token provider (if any),
    /// trusting nothing in the profile (see [`ProfileTrust`]).
    pub fn to_client_config(&self) -> Result<(ClientConfig, Option<Arc<dyn TokenProvider>>)> {
        self.to_client_config_with(ProfileTrust::default())
    }

    /// Like [`Self::to_client_config`] with explicit permissions.
    pub fn to_client_config_with(
        &self,
        trust: ProfileTrust,
    ) -> Result<(ClientConfig, Option<Arc<dyn TokenProvider>>)> {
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
                        if !trust.allow_token_command {
                            bail!(
                                "this profile runs a shell command to get tokens (oauth_token_command); \
                                 pass --allow-token-command or set RIGEL_KAFKA_ALLOW_COMMAND=1 if you trust it"
                            );
                        }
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
                // Same rule as the TLS-weakening `[properties]`: a shared profile file
                // must not switch certificate checks off on its own.
                if !trust.allow_insecure_properties {
                    bail!(
                        "the profile sets tls.insecure_skip_verify, which turns off certificate \
                         verification: pass --insecure to allow it"
                    );
                }
                c.set("enable.ssl.certificate.verification", "false");
            }
        }
        for (k, v) in &self.properties {
            let key = k.to_ascii_lowercase();
            if DENIED_PROPERTIES.contains(&key.as_str()) {
                bail!(
                    "property `{k}` is not allowed in a profile (it can load code or run programs)"
                );
            }
            if INSECURE_PROPERTIES.contains(&key.as_str()) && !trust.allow_insecure_properties {
                bail!("property `{k}` weakens TLS verification: pass --insecure to allow it");
            }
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
        let (shell, flag) = if cfg!(windows) {
            ("cmd", "/C")
        } else {
            ("sh", "-c")
        };
        let out = std::process::Command::new(shell)
            .arg(flag)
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

    fn props(k: &str, v: &str) -> KafkaProfile {
        KafkaProfile {
            brokers: "x:1".into(),
            properties: BTreeMap::from([(k.to_string(), v.to_string())]),
            ..Default::default()
        }
    }

    #[test]
    fn dangerous_properties_are_rejected() {
        for k in [
            "plugin.library.paths",
            "ssl.engine.location",
            "SASL.Kerberos.Kinit.Cmd",
            "ssl.engine.id",
        ] {
            let e = props(k, "x").to_client_config_with(ProfileTrust {
                allow_token_command: true,
                allow_insecure_properties: true,
            });
            assert!(e.is_err(), "{k} must be rejected");
        }
        assert!(props("fetch.min.bytes", "1").to_client_config().is_ok());
    }

    #[test]
    fn tls_weakening_properties_need_insecure() {
        for (k, v) in [
            ("enable.ssl.certificate.verification", "false"),
            ("ssl.endpoint.identification.algorithm", "none"),
        ] {
            assert!(props(k, v).to_client_config().is_err());
            let ok = ProfileTrust {
                allow_insecure_properties: true,
                ..Default::default()
            };
            assert!(props(k, v).to_client_config_with(ok).is_ok());
        }
    }

    #[test]
    fn insecure_skip_verify_needs_insecure() {
        let p = KafkaProfile {
            brokers: "x:1".into(),
            tls: Some(TlsConfig {
                enabled: true,
                insecure_skip_verify: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(p.to_client_config().is_err());
        let ok = ProfileTrust {
            allow_insecure_properties: true,
            ..Default::default()
        };
        let (c, _) = p.to_client_config_with(ok).unwrap();
        assert_eq!(c.get("enable.ssl.certificate.verification"), Some("false"));
    }

    #[test]
    fn token_command_needs_opt_in() {
        let p = KafkaProfile {
            brokers: "x:1".into(),
            sasl: Some(SaslConfig {
                mechanism: Some(SaslMechanism::OAuthBearer),
                oauth_token_command: Some("touch /tmp/should-not-run".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(p.to_client_config().is_err());
        let ok = ProfileTrust {
            allow_token_command: true,
            ..Default::default()
        };
        assert!(p.to_client_config_with(ok).is_ok());
    }

    #[test]
    fn debug_output_hides_secrets() {
        let mut p = props("sasl.password", "propsecret");
        p.sasl = Some(SaslConfig {
            mechanism: Some(SaslMechanism::Plain),
            password: Some("pwsecret".into()),
            oauth_token: Some("tokensecret".into()),
            ..Default::default()
        });
        p.tls = Some(TlsConfig {
            key_password: Some("keysecret".into()),
            ..Default::default()
        });
        p.registry = Some(RegistryConfig {
            url: "http://r".into(),
            password: Some("regsecret".into()),
            bearer_token: Some("regtoken".into()),
            ..Default::default()
        });
        let d = format!("{p:?}");
        for s in [
            "propsecret",
            "pwsecret",
            "tokensecret",
            "keysecret",
            "regsecret",
            "regtoken",
        ] {
            assert!(!d.contains(s), "Debug leaked {s}: {d}");
        }
    }

    #[test]
    fn msk_iam_forces_tls_and_plain_warns() {
        let mut p = KafkaProfile {
            brokers: "x:1".into(),
            sasl: Some(SaslConfig {
                mechanism: Some(SaslMechanism::OAuthBearer),
                aws_msk_iam_region: Some("us-east-1".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(p.security_protocol(), "SASL_SSL");
        p.sasl = Some(SaslConfig {
            mechanism: Some(SaslMechanism::Plain),
            ..Default::default()
        });
        assert_eq!(p.warnings().len(), 1);
        p.registry = Some(RegistryConfig {
            url: "http://r".into(),
            username: Some("u".into()),
            ..Default::default()
        });
        assert_eq!(p.warnings().len(), 2);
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
