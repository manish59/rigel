//! The resolver: parses a reference, picks the provider, caches the value for a TTL
//! (in memory only, never on disk) and plugs into the engine as a [`SecretResolver`].

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use rigel_engine::secret_refs::{ResolveFuture, SecretResolver};

use crate::providers::Ctx;
use crate::providers::aws::{self, AwsConfig};
use crate::providers::azure::{Azure, AzureConfig};
use crate::providers::gcp::{Gcp, GcpConfig};
use crate::providers::local;
use crate::providers::vault::{Vault, VaultConfig};
use crate::reference::{RefError, Reference, Scheme};

/// Default cache lifetime of a resolved value.
pub const DEFAULT_TTL: Duration = Duration::from_secs(300);

/// Settings for every provider plus the cache TTL and clock.
#[derive(Debug, Clone)]
pub struct Config {
    /// HashiCorp Vault.
    pub vault: VaultConfig,
    /// AWS Secrets Manager.
    pub aws: AwsConfig,
    /// Azure Key Vault.
    pub azure: AzureConfig,
    /// GCP Secret Manager.
    pub gcp: GcpConfig,
    /// How long a resolved value is reused within this resolver.
    pub ttl: Duration,
    /// Clock (cache expiry, SigV4 date, JWT claims); injectable for tests.
    pub now: fn() -> SystemTime,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            vault: VaultConfig::default(),
            aws: AwsConfig::default(),
            azure: AzureConfig::default(),
            gcp: GcpConfig::default(),
            ttl: DEFAULT_TTL,
            now: SystemTime::now,
        }
    }
}

impl Config {
    /// Every provider configured from its standard environment variables.
    pub fn from_env() -> Self {
        Self {
            vault: VaultConfig::from_env(),
            aws: AwsConfig::from_env(),
            azure: AzureConfig::from_env(),
            gcp: GcpConfig::from_env(),
            ..Self::default()
        }
    }
}

/// Resolves references. Create one per run; values are cached in memory for `ttl`.
pub struct SecretsResolver {
    cfg: Config,
    http: reqwest::Client,
    vault_http: reqwest::Client,
    vault: Vault,
    azure: Azure,
    gcp: Gcp,
    cache: Mutex<HashMap<String, (String, SystemTime)>>,
}

impl std::fmt::Debug for SecretsResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretsResolver")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

fn client(ca: Option<&std::path::Path>) -> Result<reqwest::Client, RefError> {
    let mut b = reqwest::Client::builder()
        .user_agent(concat!("rigel/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30));
    if let Some(p) = ca {
        let pem = std::fs::read(p)
            .map_err(|_| RefError::new(format!("cannot read Vault CA file {}", p.display())))?;
        let cert = reqwest::Certificate::from_pem(&pem)
            .map_err(|_| RefError::new("Vault CA file is not a PEM certificate"))?;
        b = b.add_root_certificate(cert);
    }
    b.build()
        .map_err(|_| RefError::new("cannot build the HTTP client"))
}

impl SecretsResolver {
    /// Build a resolver (reads the Vault CA file, if configured).
    pub fn new(cfg: Config) -> Result<Self, RefError> {
        Ok(Self {
            http: client(None)?,
            vault_http: client(cfg.vault.ca_cert.as_deref())?,
            cfg,
            vault: Vault::default(),
            azure: Azure::default(),
            gcp: Gcp::default(),
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// Resolve `reference`, from the cache when fresh. Errors never contain the value.
    pub async fn get(&self, reference: &str) -> Result<String, RefError> {
        let now = (self.cfg.now)();
        if let Some((v, at)) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(reference.trim())
            && *at > now
        {
            return Ok(v.clone());
        }
        let r = Reference::parse(reference)?;
        let value = self.fetch(&r).await?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(r.raw.clone(), (value.clone(), now + self.cfg.ttl));
        Ok(value)
    }

    async fn fetch(&self, r: &Reference) -> Result<String, RefError> {
        let cx = Ctx {
            http: &self.http,
            now: self.cfg.now,
        };
        match r.scheme {
            Scheme::Vault => {
                let cx = Ctx {
                    http: &self.vault_http,
                    now: self.cfg.now,
                };
                self.vault.fetch(&self.cfg.vault, &cx, r).await
            }
            Scheme::AwsSm => aws::fetch(&self.cfg.aws, &cx, r).await,
            Scheme::AzureKv => self.azure.fetch(&self.cfg.azure, &cx, r).await,
            Scheme::GcpSm => self.gcp.fetch(&self.cfg.gcp, &cx, r).await,
            Scheme::Env => local::env(r),
            Scheme::Keychain => {
                let r = r.clone();
                tokio::task::spawn_blocking(move || local::keychain(&r))
                    .await
                    .map_err(|_| RefError::new("keychain lookup failed"))?
            }
        }
    }

    /// Every value currently cached (for registering with a redactor).
    pub fn cached_values(&self) -> Vec<String> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|(v, _)| v.clone())
            .collect()
    }
}

impl SecretResolver for SecretsResolver {
    fn resolve<'a>(&'a self, reference: &'a str) -> ResolveFuture<'a> {
        Box::pin(async move { self.get(reference).await.map_err(|e| e.message) })
    }
}
