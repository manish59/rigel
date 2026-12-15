//! Kafka connection profile and its mapping to librdkafka settings.
//!
//! Kafka connections live with the other messaging connections, in
//! `messaging/<name>.toml` (`kind = "kafka"`; the file `messaging/kafka.toml` needs no
//! `kind`). The older `kafka/<name>.kafka.toml` files are still read, with a one-line
//! deprecation warning (see [`KafkaProfile::locate`]).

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
    /// Name of the secret holding the password (variables, keychain, `RIGEL_SECRET_<NAME>`;
    /// see [`KafkaProfile::fill_named_secrets`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_var: Option<String>,
    /// Static OAuth bearer token.
    #[serde(default)]
    pub oauth_token: Option<String>,
    /// Environment variable holding the OAuth token.
    #[serde(default)]
    pub oauth_token_env: Option<String>,
    /// Name of the secret holding the OAuth token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_token_var: Option<String>,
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
    /// Name of the secret holding the private key password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_password_var: Option<String>,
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
            .field("password_var", &self.password_var)
            .field("oauth_token", &redact(&self.oauth_token))
            .field("oauth_token_env", &self.oauth_token_env)
            .field("oauth_token_var", &self.oauth_token_var)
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
            .field("key_password_var", &self.key_password_var)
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

/// Folder of Kafka connections (shared with the other messaging connections).
pub const CONNECTIONS_DIR: &str = "messaging";
/// The older folder of Kafka profiles (`kafka/<name>.kafka.toml`), still read.
pub const LEGACY_DIR: &str = "kafka";

/// Where a named Kafka connection was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// The file.
    pub path: PathBuf,
    /// In the deprecated `kafka/` folder.
    pub legacy: bool,
}

/// Keys of a messaging connection file that are not profile settings.
const CONNECTION_KEYS: &[&str] = &[
    "kind",
    "environments",
    "env",
    "allow_publish",
    "group",
    "profile",
    "tls",
    "sasl_mechanism",
    "sasl_username",
    "sasl_password_env",
    "sasl_password_var",
    "sasl_password",
];

/// Whether a messaging connection file is a Kafka one: `kind = "kafka"`, or no `kind` (the
/// older one-file-per-kind layout, where items name the file with `profile`).
fn is_kafka_table(t: &toml::Table) -> bool {
    t.get("kind")
        .and_then(toml::Value::as_str)
        .is_none_or(|k| k.trim().eq_ignore_ascii_case("kafka"))
}

impl KafkaProfile {
    /// Whether this profile turns TLS certificate or hostname checks off
    /// (`tls.insecure_skip_verify`, or a TLS-weakening `[properties]` entry), for the
    /// policy's `forbid_insecure_tls` (RIGEL-AUDIT-099).
    pub fn weakens_tls(&self) -> bool {
        // `insecure_skip_verify` is applied only with TLS on (`to_client_config`).
        self.tls
            .as_ref()
            .is_some_and(|t| t.enabled && t.insecure_skip_verify)
            || self.properties.iter().any(|(k, v)| {
                let v = v.trim().to_ascii_lowercase();
                match k.to_ascii_lowercase().as_str() {
                    // librdkafka reads true, t, 1 (and their opposites) as booleans.
                    "enable.ssl.certificate.verification" => {
                        !matches!(v.as_str(), "true" | "t" | "1")
                    }
                    "ssl.endpoint.identification.algorithm" => v != "https",
                    _ => false,
                }
            })
    }

    /// Parses a profile from TOML.
    pub fn from_toml(text: &str) -> Result<Self> {
        toml::from_str(text).context("invalid Kafka profile")
    }

    /// A profile from a messaging connection file (`messaging/<name>.toml`): the profile
    /// settings (`brokers`, `[sasl]`, `[tls]`, `[registry]`, `[properties]`) plus the flat
    /// keys items use (`tls = true`, `sasl_mechanism`, `sasl_username`, `sasl_password_var`).
    pub fn from_table(t: &toml::Table) -> Result<Self> {
        let mut rest = t.clone();
        for k in CONNECTION_KEYS {
            if *k != "tls" || !rest.get("tls").is_some_and(toml::Value::is_table) {
                rest.remove(*k);
            }
        }
        let mut p: Self = rest.try_into().context("invalid Kafka connection")?;
        let flat = |k: &str| t.get(k).and_then(toml::Value::as_str).map(str::to_owned);
        if t.get("tls").and_then(toml::Value::as_bool) == Some(true) {
            p.tls.get_or_insert_with(Default::default).enabled = true;
        }
        if let Some(m) = flat("sasl_mechanism") {
            let sasl = p.sasl.get_or_insert_with(Default::default);
            sasl.mechanism = Some(m.parse()?);
            if let Some(u) = flat("sasl_username") {
                sasl.username = Some(u);
            }
            let oauth = sasl.mechanism == Some(SaslMechanism::OAuthBearer);
            if let Some(v) = flat("sasl_password_var") {
                if oauth {
                    sasl.oauth_token_var = Some(v);
                } else {
                    sasl.password_var = Some(v);
                }
            }
            // A value filled in memory from `sasl_password_var` (never saved like this).
            if let Some(v) = flat("sasl_password") {
                if oauth {
                    sasl.oauth_token = Some(v);
                } else {
                    sasl.password = Some(v);
                }
            }
            if let Some(v) = flat("sasl_password_env") {
                if oauth {
                    sasl.oauth_token_env = Some(v);
                } else {
                    sasl.password_env = Some(v);
                }
            }
        }
        Ok(p)
    }

    /// Loads `path`: a messaging connection file, or an older `*.kafka.toml` profile.
    /// `{{variables}}` stay as written; see [`Self::load_in`].
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_in(path, None, &|s| s.to_owned())
    }

    /// Loads `path` for environment `env`, with `{{variables}}` filled in by `interp` (the
    /// active environment's variables). Refused when the connection is not offered in `env`
    /// (its `environments` tag).
    pub fn load_in(
        path: &Path,
        env: Option<&str>,
        interp: &dyn Fn(&str) -> String,
    ) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut t: toml::Table = text
            .parse()
            .with_context(|| format!("{}: invalid TOML", path.display()))?;
        if t.contains_key("env") {
            anyhow::bail!(
                "{}: {}",
                path.display(),
                rigel_model::connection::ENV_SECTIONS_GONE
            );
        }
        rigel_model::connection::interpolate_table(&mut t, interp);
        let legacy = path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(".kafka.toml"));
        if legacy {
            return toml::Value::Table(t)
                .try_into()
                .context("invalid Kafka profile")
                .with_context(|| path.display().to_string());
        }
        // A profile named by a direct path may have no `kind`: only a connection file
        // (which has one) carries an `environments` tag to check.
        if env.is_some() && t.contains_key("kind") {
            use rigel_model::connection::{ConnectionInfo, Family};
            let name = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let info = ConnectionInfo::from_table(&name, Family::Messaging, path.into(), &t)
                .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
            info.check_environment(env)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        Self::from_table(&t).with_context(|| path.display().to_string())
    }

    /// Where the connection `name` lives under the collection `dir`: `messaging/<name>.toml`
    /// (a Kafka connection), else the deprecated `kafka/<name>.kafka.toml`.
    pub fn locate(name: &str, dir: &Path) -> Option<Located> {
        if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
            return None;
        }
        let current = dir.join(CONNECTIONS_DIR).join(format!("{name}.toml"));
        let is_kafka = std::fs::read_to_string(&current)
            .ok()
            .and_then(|t| t.parse::<toml::Table>().ok())
            .is_some_and(|t| is_kafka_table(&t));
        if is_kafka {
            return Some(Located {
                path: current,
                legacy: false,
            });
        }
        let old = dir.join(LEGACY_DIR).join(format!("{name}.kafka.toml"));
        old.is_file().then_some(Located {
            path: old,
            legacy: true,
        })
    }

    /// The one-line warning for a profile read from the deprecated folder.
    pub fn legacy_warning(path: &Path) -> String {
        format!(
            "warning: {} is in the deprecated kafka/ folder: move it to messaging/<name>.toml \
             with kind = \"kafka\" (same settings)",
            path.display()
        )
    }

    /// Finds a profile by path, or by name (see [`Self::locate`]); also returns the
    /// deprecation warning when it came from the old folder.
    pub fn resolve_noting(name_or_path: &str, dir: &Path) -> Result<(Self, Option<String>)> {
        Self::resolve_noting_in(name_or_path, dir, None, &|s| s.to_owned())
    }

    /// [`Self::resolve_noting`] for environment `env`, with `{{variables}}` filled in by
    /// `interp` (see [`Self::load_in`]).
    pub fn resolve_noting_in(
        name_or_path: &str,
        dir: &Path,
        env: Option<&str>,
        interp: &dyn Fn(&str) -> String,
    ) -> Result<(Self, Option<String>)> {
        let direct = Path::new(name_or_path);
        if direct.is_file() {
            return Ok((Self::load_in(direct, env, interp)?, None));
        }
        match Self::locate(name_or_path, dir) {
            Some(l) => {
                let warning = l.legacy.then(|| Self::legacy_warning(&l.path));
                Ok((Self::load_in(&l.path, env, interp)?, warning))
            }

            None => bail!(
                "no Kafka connection `{name_or_path}` (looked for the path, {} and {})",
                dir.join(CONNECTIONS_DIR)
                    .join(format!("{name_or_path}.toml"))
                    .display(),
                dir.join(LEGACY_DIR)
                    .join(format!("{name_or_path}.kafka.toml"))
                    .display()
            ),
        }
    }

    /// Finds a profile by path, or by name (see [`Self::locate`]); prints the deprecation
    /// warning to stderr when it came from the old folder.
    pub fn resolve(name_or_path: &str, dir: &Path) -> Result<Self> {
        let (p, warning) = Self::resolve_noting(name_or_path, dir)?;
        if let Some(w) = warning {
            eprintln!("{w}");
        }
        Ok(p)
    }

    /// Fill the secrets named by `*_var` keys (`sasl.password_var`, `sasl.oauth_token_var`,
    /// `tls.key_password_var`, `registry.password_var`, `registry.bearer_token_var`) through
    /// `lookup` (variables, keychain, `RIGEL_SECRET_<NAME>`). A named secret that cannot be
    /// found is an error naming it.
    pub fn fill_named_secrets(&mut self, lookup: &dyn Fn(&str) -> Option<String>) -> Result<()> {
        let get = |name: &str, key: &str| -> Result<String> {
            lookup(name).with_context(|| {
                format!(
                    "secret `{name}` ({key}) not found: set it as a secret variable of the \
                     environment, sign in to store it in the keychain, or set RIGEL_SECRET_{name}"
                )
            })
        };
        if let Some(s) = &mut self.sasl {
            if let Some(n) = s.password_var.clone() {
                s.password = Some(get(&n, "sasl.password_var")?);
            }
            if let Some(n) = s.oauth_token_var.clone() {
                s.oauth_token = Some(get(&n, "sasl.oauth_token_var")?);
            }
        }
        if let Some(t) = &mut self.tls
            && let Some(n) = t.key_password_var.clone()
        {
            t.key_password = Some(get(&n, "tls.key_password_var")?);
        }
        if let Some(r) = &mut self.registry {
            if let Some(n) = r.password_var.clone() {
                r.password = Some(get(&n, "registry.password_var")?);
            }
            if let Some(n) = r.bearer_token_var.clone() {
                r.bearer_token = Some(get(&n, "registry.bearer_token_var")?);
            }
        }
        Ok(())
    }

    /// The secret names this profile needs (`*_var` keys) and are not filled yet.
    pub fn named_secrets(&self) -> Vec<String> {
        let mut v = Vec::new();
        if let Some(s) = &self.sasl {
            if s.password.is_none() {
                v.extend(s.password_var.clone());
            }
            if s.oauth_token.is_none() {
                v.extend(s.oauth_token_var.clone());
            }
        }
        if let Some(t) = &self.tls
            && t.key_password.is_none()
        {
            v.extend(t.key_password_var.clone());
        }
        if let Some(r) = &self.registry {
            if r.password.is_none() {
                v.extend(r.password_var.clone());
            }
            if r.bearer_token.is_none() {
                v.extend(r.bearer_token_var.clone());
            }
        }
        v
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

    /// A hash of what decides the tokens this provider hands out (the token or command,
    /// region, credentials), so clients with different sources are told apart. Only the
    /// hash leaves; implementations must not return a value in the clear.
    fn fingerprint(&self) -> u64 {
        0
    }
}

/// Hash of `parts`, in order.
pub(crate) fn hash_of(parts: &[&str]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

struct StaticToken(String);

impl TokenProvider for StaticToken {
    fn fingerprint(&self) -> u64 {
        hash_of(&["static", &self.0])
    }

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
    fn fingerprint(&self) -> u64 {
        hash_of(&["command", &self.0])
    }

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

    /// ADR 0038: a named Kafka profile uses `{{variables}}` from the active environment.
    #[test]
    fn named_profile_fills_variables_from_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.toml");
        std::fs::write(
            &path,
            "kind = \"kafka\"\nbrokers = \"{{kafka_host}}:9092\"\n\n[sasl]\nmechanism = \"PLAIN\"\nusername = \"{{kafka_user}}\"\n",
        )
        .unwrap();
        for (env, host) in [("dev", "localhost"), ("staging", "kafka.staging")] {
            let interp = |s: &str| {
                s.replace("{{kafka_host}}", host)
                    .replace("{{kafka_user}}", "svc")
            };
            let p = KafkaProfile::load_in(&path, Some(env), &interp).unwrap();
            assert_eq!(p.brokers, format!("{host}:9092"));
            assert_eq!(p.sasl.unwrap().username.as_deref(), Some("svc"));
        }
        // Without an interpolator the references stay as written.
        assert_eq!(
            KafkaProfile::load(&path).unwrap().brokers,
            "{{kafka_host}}:9092"
        );
    }

    #[test]
    fn direct_path_profile_without_a_kind_loads_in_an_environment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kafka-local.toml");
        std::fs::write(&path, "brokers = \"localhost:9092\"\n").unwrap();
        let p = KafkaProfile::load_in(&path, Some("dev"), &|s| s.to_owned()).unwrap();
        assert_eq!(p.brokers, "localhost:9092");
    }

    #[test]
    fn environment_sections_are_refused_with_or_without_an_environment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.toml");
        std::fs::write(
            &path,
            "kind = \"kafka\"\nbrokers = \"a:1\"\n[env.prod]\nbrokers = \"b:1\"\n",
        )
        .unwrap();
        for env in [None, Some("prod")] {
            let e = KafkaProfile::load_in(&path, env, &|s| s.to_owned()).unwrap_err();
            assert!(e.to_string().contains("no longer supported"), "{e}");
        }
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

    /// RIGEL-AUDIT-099: what counts as turning TLS checks off for `forbid_insecure_tls`.
    #[test]
    fn weakens_tls_reads_the_flag_and_the_properties() {
        let p = |text: &str| KafkaProfile::from_toml(text).unwrap();
        assert!(!p("brokers = \"b:9093\"\n").weakens_tls());
        assert!(
            p("brokers = \"b\"\n[tls]\nenabled = true\ninsecure_skip_verify = true\n")
                .weakens_tls()
        );
        // Without TLS the flag is never applied.
        assert!(!p("brokers = \"b\"\n[tls]\ninsecure_skip_verify = true\n").weakens_tls());
        assert!(
            !p("brokers = \"b\"\n[properties]\n\"enable.ssl.certificate.verification\" = \"1\"\n")
                .weakens_tls()
        );
        assert!(
            p("brokers = \"b\"\n[properties]\n\"enable.ssl.certificate.verification\" = \"false\"\n")
                .weakens_tls()
        );
        assert!(
            !p("brokers = \"b\"\n[properties]\n\"enable.ssl.certificate.verification\" = \"true\"\n")
                .weakens_tls()
        );
        assert!(
            p("brokers = \"b\"\n[properties]\n\"SSL.Endpoint.Identification.Algorithm\" = \"\"\n")
                .weakens_tls()
        );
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

    #[test]
    fn messaging_folder_wins_and_the_old_folder_warns() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("kafka")).unwrap();
        std::fs::create_dir(d.path().join("messaging")).unwrap();
        std::fs::write(
            d.path().join("kafka/dev.kafka.toml"),
            "brokers = \"old:9092\"",
        )
        .unwrap();
        let (p, w) = KafkaProfile::resolve_noting("dev", d.path()).unwrap();
        assert_eq!(p.brokers, "old:9092");
        let w = w.unwrap();
        assert!(w.contains("deprecated") && w.contains("messaging/"), "{w}");
        assert_eq!(w.lines().count(), 1);
        std::fs::write(
            d.path().join("messaging/dev.toml"),
            "kind = \"kafka\"\nenvironments = [\"dev\"]\nbrokers = \"new:9092\"\n",
        )
        .unwrap();
        let (p, w) = KafkaProfile::resolve_noting("dev", d.path()).unwrap();
        assert_eq!((p.brokers.as_str(), w), ("new:9092", None));
        // A messaging file of another kind is not a Kafka connection.
        std::fs::write(d.path().join("messaging/q.toml"), "kind = \"amqp\"\n").unwrap();
        assert!(KafkaProfile::locate("q", d.path()).is_none());
        assert!(KafkaProfile::locate("../x", d.path()).is_none());
    }

    #[test]
    fn connection_tables_take_nested_and_flat_keys() {
        let t: toml::Table = r#"
kind = "kafka"
environments = ["prod"]
brokers = "b:9093"
tls = true
sasl_mechanism = "scram-sha-512"
sasl_username = "app"
sasl_password_var = "EVENTS_PASSWORD"
[registry]
url = "https://r"
bearer_token_var = "REG_TOKEN"
"#
        .parse()
        .unwrap();
        let mut p = KafkaProfile::from_table(&t).unwrap();
        assert!(p.tls.as_ref().unwrap().enabled);
        assert_eq!(p.security_protocol(), "SASL_SSL");
        assert_eq!(p.named_secrets(), ["EVENTS_PASSWORD", "REG_TOKEN"]);
        let missing = p.clone().fill_named_secrets(&|_| None).unwrap_err();
        assert!(format!("{missing:#}").contains("RIGEL_SECRET_EVENTS_PASSWORD"));
        p.fill_named_secrets(&|n| Some(format!("value-of-{n}")))
            .unwrap();
        assert_eq!(
            p.sasl.as_ref().unwrap().password.as_deref(),
            Some("value-of-EVENTS_PASSWORD")
        );
        assert!(p.named_secrets().is_empty());
        assert!(!format!("{p:?}").contains("value-of"));
        let nested: toml::Table =
            "kind = \"kafka\"\nbrokers = \"b\"\n[tls]\nenabled = true\nkey_password_var = \"K\"\n"
                .parse()
                .unwrap();
        let p = KafkaProfile::from_table(&nested).unwrap();
        assert_eq!(p.named_secrets(), ["K"]);
    }
}
