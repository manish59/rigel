//! Secret references for the Safety window: list, set, resolve and the
//! session-only provider settings. No UI here.
//!
//! Values never go to disk: a reference (`vault://...`) is not a secret value
//! and is saved in the collection; a value you type goes to the OS keychain.
//! Resolved values stay in memory, masked in every message.

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use rigel_model::{Environment, Variable, fs, is_reference};
use rigel_secrets::{Config, Reference, SecretKey, SecretStore, SecretsResolver};

use crate::panels::env::secrets::scope_id;

/// Reference templates shown as quick-fill chips: `(label, template)`.
pub const TEMPLATES: &[(&str, &str)] = &[
    ("Vault", "vault://secret/data/app#password"),
    ("AWS", "aws-sm://prod/db#password"),
    ("Azure", "azure-kv://my-vault/db-password"),
    ("GCP", "gcp-sm://projects/my-project/secrets/db-password"),
    ("Keychain", "keychain://my-service/my-account"),
    ("Env", "env://DB_PASSWORD"),
];

/// How a secret variable gets its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// An external reference; `provider` is its human name.
    Reference {
        /// The reference text (not a secret).
        raw: String,
        /// `Vault`, `AWS Secrets Manager`, ...
        provider: &'static str,
    },
    /// A value held in the OS keychain.
    Keychain {
        /// A value is stored.
        present: bool,
    },
}

/// One secret variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRow {
    /// Environment name; `None` for a collection variable.
    pub env: Option<String>,
    /// Variable name.
    pub name: String,
    /// Where the value comes from.
    pub source: Source,
}

impl SecretRow {
    /// `collection` or the environment name.
    pub fn scope_label(&self) -> &str {
        self.env.as_deref().unwrap_or("collection")
    }
}

/// `**** (N chars)`: never any part of the value.
pub fn masked(value: &str) -> String {
    format!("**** ({} chars)", value.chars().count())
}

/// Human provider name of a reference, or why it is not one.
pub fn provider_of(raw: &str) -> Result<&'static str, String> {
    if !is_reference(raw) {
        return Err(
            "not a reference: use vault://, aws-sm://, azure-kv://, gcp-sm://, keychain:// or env://"
                .into(),
        );
    }
    Reference::parse(raw)
        .map(|r| r.scheme.provider())
        .map_err(|e| e.message)
}

fn rows_of(
    env: Option<&str>,
    vars: &[Variable],
    store: &dyn SecretStore,
    scope: &str,
) -> Vec<SecretRow> {
    vars.iter()
        .filter(|v| v.secret)
        .map(|v| SecretRow {
            env: env.map(str::to_owned),
            name: v.key.clone(),
            source: match provider_of(&v.value) {
                Ok(provider) => Source::Reference {
                    raw: v.value.trim().to_owned(),
                    provider,
                },
                Err(_) => Source::Keychain {
                    present: store
                        .get(&SecretKey::new(scope, env, &v.key))
                        .is_ok_and(|s| s.is_some()),
                },
            },
        })
        .collect()
}

/// Every secret variable of the project's environments (ADR 0030: variables live only
/// there).
pub fn list(root: &Path, store: &dyn SecretStore) -> Result<Vec<SecretRow>, String> {
    let c = fs::load_collection(root).map_err(|e| e.to_string())?;
    let scope = scope_id(root);
    let mut out = Vec::new();
    for e in &c.environments {
        out.extend(rows_of(Some(&e.name), &e.variables, store, &scope));
    }
    Ok(out)
}

fn upsert(vars: &mut Vec<Variable>, name: &str, value: String) {
    match vars.iter_mut().find(|v| v.key == name) {
        Some(v) => {
            v.secret = true;
            v.value = value;
        }
        None => vars.push(Variable {
            key: name.to_owned(),
            value,
            secret: true,
            ..Variable::default()
        }),
    }
}

fn edit_vars(
    root: &Path,
    env: Option<&str>,
    f: impl FnOnce(&mut Vec<Variable>),
) -> Result<(), String> {
    let c = fs::load_collection(root).map_err(|e| e.to_string())?;
    match env {
        None => Err("Choose an environment: variables live in environments".into()),
        Some(n) => {
            let mut e: Environment = c
                .environment(n)
                .cloned()
                .ok_or_else(|| format!("no environment named {n:?}"))?;
            f(&mut e.variables);
            fs::save_environment(root, &e)
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
    }
}

/// Save secret variable `name` holding the reference `raw`.
pub fn set_reference(root: &Path, env: Option<&str>, name: &str, raw: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Name the variable".into());
    }
    provider_of(raw.trim())?;
    let raw = raw.trim().to_owned();
    edit_vars(root, env, |v| upsert(v, name, raw))
}

/// Save secret variable `name` with its value in the keychain only.
pub fn set_keychain_value(
    store: &dyn SecretStore,
    root: &Path,
    env: Option<&str>,
    name: &str,
    value: &str,
) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Name the variable".into());
    }
    if value.is_empty() {
        return Err("Enter the value to store".into());
    }
    store
        .set(&SecretKey::new(scope_id(root), env, name), value)
        .map_err(|e| e.to_string())?;
    edit_vars(root, env, |v| upsert(v, name, String::new()))
}

/// Remove a secret variable and its keychain entry.
pub fn remove(
    store: &dyn SecretStore,
    root: &Path,
    env: Option<&str>,
    name: &str,
) -> Result<(), String> {
    edit_vars(root, env, |v| v.retain(|x| x.key != name))?;
    store
        .delete(&SecretKey::new(scope_id(root), env, name))
        .map_err(|e| e.to_string())
}

// ---- providers ---------------------------------------------------------------

/// Provider settings typed in the window. Kept in memory for the session and
/// layered over the standard environment variables; never written to disk.
#[derive(Debug, Clone, Default)]
pub struct SessionCfg {
    /// `VAULT_ADDR`.
    pub vault_addr: String,
    /// `VAULT_TOKEN`.
    pub vault_token: String,
    /// `VAULT_NAMESPACE`.
    pub vault_namespace: String,
    /// AWS region.
    pub aws_region: String,
    /// Azure Key Vault access token.
    pub azure_token: String,
    /// GCP Secret Manager access token.
    pub gcp_token: String,
}

fn some(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

impl SessionCfg {
    /// Environment-derived config with these settings on top.
    pub fn config(&self) -> Config {
        let mut c = Config::from_env();
        if let Some(v) = some(&self.vault_addr) {
            c.vault.addr = Some(v);
        }
        if let Some(v) = some(&self.vault_token) {
            c.vault.token = Some(v);
        }
        if let Some(v) = some(&self.vault_namespace) {
            c.vault.namespace = Some(v);
        }
        if let Some(v) = some(&self.aws_region) {
            c.aws.region = Some(v);
        }
        if let Some(v) = some(&self.azure_token) {
            c.azure.access_token = Some(v);
        }
        if let Some(v) = some(&self.gcp_token) {
            c.gcp.access_token = Some(v);
        }
        c
    }
}

/// Whether each provider has what it needs: `(provider, ready, what is missing or used)`.
pub fn provider_status(c: &Config) -> Vec<(&'static str, bool, String)> {
    let vault = c.vault.addr.is_some()
        && (c.vault.token.is_some()
            || c.vault.login.is_some()
            || c.vault.token_file.as_ref().is_some_and(|p| p.is_file()));
    let aws = c.aws.credentials.is_some() && (c.aws.region.is_some() || c.aws.endpoint.is_some());
    let azure = c.azure.access_token.is_some()
        || (c.azure.tenant_id.is_some()
            && c.azure.client_id.is_some()
            && c.azure.client_secret.is_some());
    let gcp = c.gcp.access_token.is_some() || c.gcp.service_account.is_some();
    let note =
        |ok: bool, ready: &str, missing: &str| (ok, if ok { ready } else { missing }.to_owned());
    let mut out = Vec::new();
    for (name, ok, ready, missing) in [
        (
            "Vault",
            vault,
            "address and credentials set",
            "needs VAULT_ADDR and a token, AppRole or Kubernetes login",
        ),
        (
            "AWS Secrets Manager",
            aws,
            "credentials and region set",
            "needs AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY and AWS_REGION",
        ),
        (
            "Azure Key Vault",
            azure,
            "credentials set",
            "needs an access token or AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET",
        ),
        (
            "GCP Secret Manager",
            gcp,
            "credentials set",
            "needs an access token or GOOGLE_APPLICATION_CREDENTIALS",
        ),
    ] {
        let (ok, text) = note(ok, ready, missing);
        out.push((name, ok, text));
    }
    out.push(("OS keychain", true, "always available".into()));
    out.push(("Environment", true, "reads this app's environment".into()));
    out
}

static SESSION: OnceLock<Mutex<SessionCfg>> = OnceLock::new();
static RESOLVER: OnceLock<Mutex<Option<Arc<SecretsResolver>>>> = OnceLock::new();

fn session() -> &'static Mutex<SessionCfg> {
    SESSION.get_or_init(Mutex::default)
}

fn resolver_slot() -> &'static Mutex<Option<Arc<SecretsResolver>>> {
    RESOLVER.get_or_init(Mutex::default)
}

/// The session settings (for the form).
pub fn session_cfg() -> SessionCfg {
    session().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Use `cfg` for every resolution from now on (drops cached values).
pub fn apply_session(cfg: SessionCfg) {
    *session().lock().unwrap_or_else(|e| e.into_inner()) = cfg;
    *resolver_slot().lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The shared resolver (built on first use from the session settings).
pub fn resolver() -> Result<Arc<SecretsResolver>, String> {
    let mut slot = resolver_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = slot.as_ref() {
        return Ok(r.clone());
    }
    let r = Arc::new(SecretsResolver::new(session_cfg().config()).map_err(|e| e.message)?);
    *slot = Some(r.clone());
    Ok(r)
}

/// A resolver that could not start: every reference fails with why, so a send or run that
/// needs one stops with the reason instead of sending the reference text (RIGEL-AUDIT-075).
#[derive(Debug)]
struct Unavailable(String);

impl rigel_engine::SecretResolver for Unavailable {
    fn resolve<'a>(&'a self, _reference: &'a str) -> rigel_engine::secret_refs::ResolveFuture<'a> {
        let e = format!("the secret resolver could not start: {}", self.0);
        Box::pin(async move { Err(e) })
    }
}

/// The resolver for a trusted send or run: [`resolver`], or one that reports why it could
/// not start whenever a reference needs it. Sends with no references are unaffected.
pub fn send_resolver() -> Arc<dyn rigel_engine::SecretResolver> {
    match resolver() {
        Ok(r) => r,
        Err(e) => Arc::new(Unavailable(e)),
    }
}

/// A resolved reference. `value` is for an explicit reveal only.
#[derive(Clone)]
pub struct Resolved {
    /// The value (never log or persist it).
    pub value: String,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Resolved({})", masked(&self.value))
    }
}

/// Resolve `reference` with `resolver`; errors never contain the value.
pub async fn resolve(resolver: &SecretsResolver, reference: &str) -> Result<Resolved, String> {
    provider_of(reference)?;
    let value = resolver.get(reference).await.map_err(|e| e.message)?;
    Ok(Resolved { value })
}

#[cfg(test)]
mod tests {
    /// RIGEL-AUDIT-075: a resolver that could not start fails each reference with the reason.
    #[tokio::test]
    async fn unavailable_resolver_fails_references_with_the_reason() {
        use rigel_engine::SecretResolver;
        let r = super::Unavailable("keychain locked".into());
        let e = r.resolve("vault://kv/app#token").await.unwrap_err();
        assert!(
            e.contains("could not start") && e.contains("keychain locked"),
            "{e}"
        );
    }

    use super::*;
    use rigel_secrets::{MemoryStore, resolver::Config as Cfg};

    fn collection(root: &Path) {
        std::fs::write(root.join("rigel.toml"), "name = \"demo\"\n").unwrap();
        std::fs::write(root.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
        std::fs::create_dir_all(root.join("environments")).unwrap();
        for env in ["dev", "prod"] {
            std::fs::write(
                root.join(format!("environments/{env}.toml")),
                format!("name = \"{env}\"\n[[variables]]\nkey = \"x\"\nvalue = \"1\"\n"),
            )
            .unwrap();
        }
    }

    #[test]
    fn set_reference_validates_and_round_trips_through_the_environment() {
        let d = tempfile::tempdir().unwrap();
        collection(d.path());
        let store = MemoryStore::new();
        let dev = Some("dev");
        assert!(set_reference(d.path(), dev, "db", "hunter2").is_err());
        assert!(set_reference(d.path(), dev, "", "env://X").is_err());
        // Variables live only in environments (ADR 0030): no environment, nothing saved.
        let err = set_reference(d.path(), None, "db", "env://DB_PASSWORD").unwrap_err();
        assert!(err.contains("Choose an environment"), "{err}");
        set_reference(d.path(), dev, "db", "env://DB_PASSWORD").unwrap();
        set_reference(d.path(), Some("prod"), "tok", "vault://secret/data/app#t").unwrap();
        let rows = list(d.path(), &store).unwrap();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(matches!(
            &rows[0].source,
            Source::Reference {
                provider: "environment",
                ..
            }
        ));
        assert_eq!(rows[0].scope_label(), "dev");
        assert_eq!(rows[1].scope_label(), "prod");
        // The reference is saved in the file; no literal secret is.
        let text = std::fs::read_to_string(d.path().join("environments/dev.toml")).unwrap();
        assert!(text.contains("env://DB_PASSWORD"), "{text}");
        remove(&store, d.path(), dev, "db").unwrap();
        assert_eq!(list(d.path(), &store).unwrap().len(), 1);
    }

    #[test]
    fn keychain_values_are_stored_in_the_store_and_not_in_the_file() {
        let d = tempfile::tempdir().unwrap();
        collection(d.path());
        let store = MemoryStore::new();
        let prod = Some("prod");
        set_keychain_value(&store, d.path(), prod, "api", "s3cr3t-value").unwrap();
        let text = std::fs::read_to_string(d.path().join("environments/prod.toml")).unwrap();
        assert!(
            text.contains("api") && !text.contains("s3cr3t-value"),
            "{text}"
        );
        let rows = list(d.path(), &store).unwrap();
        assert_eq!(rows[0].source, Source::Keychain { present: true });
        remove(&store, d.path(), prod, "api").unwrap();
        assert!(
            store
                .get(&SecretKey::new(scope_id(d.path()), prod, "api"))
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn env_reference_resolves_and_an_unset_one_fails_without_leaking() {
        let r = SecretsResolver::new(Cfg::default()).unwrap();
        // PATH exists in every test environment.
        let ok = resolve(&r, "env://PATH").await.unwrap();
        assert!(!ok.value.is_empty());
        assert!(!format!("{ok:?}").contains(&ok.value));
        let err = resolve(&r, "env://RIGEL_SURELY_UNSET_VARIABLE_7")
            .await
            .unwrap_err();
        assert!(!err.is_empty());
        assert!(resolve(&r, "plain-text").await.is_err());
    }

    #[test]
    fn session_settings_layer_over_the_environment_and_report_readiness() {
        let cfg = SessionCfg {
            vault_addr: "https://vault.example:8200".into(),
            vault_token: "t".into(),
            ..SessionCfg::default()
        };
        let status = provider_status(&cfg.config());
        assert!(status.iter().find(|s| s.0 == "Vault").unwrap().1);
        assert_eq!(masked("abcd"), "**** (4 chars)");
    }
}
