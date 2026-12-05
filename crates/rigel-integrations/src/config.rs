//! Connection files: `storage/<name>.toml`, `observability/<name>.toml` and `browser.toml`.
//!
//! String fields may hold `{{vars}}`. Credentials are never written in the file: a `*_var` field
//! names a secret that is looked up in the run's variables, the keychain and the process
//! environment (`RIGEL_SECRET_<NAME>` only), like database passwords.
//!
//! Every connection may carry `environments = ["dev", "prod"]` (absent: all); using it in an
//! environment it is not tagged for fails with an error naming both (see
//! [`rigel_model::connection`], shared with `messaging/`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rigel_engine::single::SendGuard;
use rigel_model::connection::{self, Family};
use rigel_script::VariableScopes;
use rigel_secrets::SecretStore;
use serde::{Deserialize, Serialize};

/// Folder of object-storage connections.
pub const STORAGE_DIR: &str = "storage";
/// Folder of log and trace backends.
pub const OBSERVABILITY_DIR: &str = "observability";
/// Collection-level browser settings.
pub const BROWSER_FILE: &str = "browser.toml";

fn default_timeout() -> u64 {
    10_000
}
fn default_max_bytes() -> u64 {
    8 * 1024 * 1024
}
fn yes() -> bool {
    true
}

/// An object-storage connection (`storage/<name>.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    /// `s3`, `minio`, `r2` or `gcs` (S3 interoperability); all speak the S3 API.
    pub kind: String,
    /// Environments the connection exists in; empty: all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<String>,
    /// Endpoint URL; defaults to `https://s3.<region>.amazonaws.com` for `s3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Signing region (`auto` for R2 and GCS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Access key id (may be `{{var}}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_key: Option<String>,
    /// Name of the secret holding the access key id (instead of `access_key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_key_var: Option<String>,
    /// Name of the secret holding the secret access key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key_var: Option<String>,
    /// Name of the secret holding a session token (temporary credentials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token_var: Option<String>,
    /// `bucket` in the path (`host/bucket/key`); default when a custom endpoint is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_style: Option<bool>,
    /// Permit `put` and `delete`. Off by default.
    #[serde(default)]
    pub allow_writes: bool,
    /// Per-request timeout.
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// Largest object body `get` returns (the rest is cut, `truncated: true`).
    #[serde(default = "default_max_bytes")]
    pub max_bytes: u64,
}

/// A log or trace backend (`observability/<name>.toml`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObsConfig {
    /// `loki`, `elasticsearch`, `opensearch`, `jaeger` or `tempo`.
    pub kind: String,
    /// Environments the connection exists in; empty: all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<String>,
    /// Base URL of the HTTP API.
    pub url: String,
    /// Elasticsearch/OpenSearch index or pattern (`app-logs-*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<String>,
    /// Timestamp field of log documents (default `@timestamp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_field: Option<String>,
    /// Field holding the log line (default: `message`, `log`, `msg`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_field: Option<String>,
    /// Basic-auth user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Name of the secret holding the basic-auth password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_var: Option<String>,
    /// Name of the secret holding a bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_var: Option<String>,
    /// Loki tenant (`X-Scope-OrgID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    /// Extra request headers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Per-request timeout.
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
}

impl std::fmt::Debug for ObsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Header values may be credentials (`Authorization`): names only.
        let headers: Vec<&String> = self.headers.keys().collect();
        f.debug_struct("ObsConfig")
            .field("kind", &self.kind)
            .field("environments", &self.environments)
            .field("url", &rigel_model::connection::redact_url(&self.url))
            .field("index", &self.index)
            .field("user", &self.user)
            .field("password_var", &self.password_var)
            .field("token_var", &self.token_var)
            .field("org_id", &self.org_id)
            .field("headers", &headers)
            .field("timeout_ms", &self.timeout_ms)
            .finish_non_exhaustive()
    }
}

/// Collection-level browser settings (`browser.toml`). The browser step is off unless
/// `enabled = true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserConfig {
    /// Allow `pm.browser` for this collection.
    #[serde(default)]
    pub enabled: bool,
    /// Path of Chrome/Chromium/Edge (default: look in the usual places, or `RIGEL_BROWSER`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    /// Run without a window (default).
    #[serde(default = "yes")]
    pub headless: bool,
    /// Per-action timeout.
    #[serde(default = "browser_timeout")]
    pub timeout_ms: u64,
    /// Pass `--no-sandbox` (containers that run as root).
    #[serde(default)]
    pub no_sandbox: bool,
    /// Allow `file://` URLs.
    #[serde(default)]
    pub allow_file_urls: bool,
}

fn browser_timeout() -> u64 {
    30_000
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            executable: None,
            headless: true,
            timeout_ms: browser_timeout(),
            no_sandbox: false,
            allow_file_urls: false,
        }
    }
}

/// Reject names that could leave the connection folder.
pub fn valid_name(name: &str) -> bool {
    rigel_model::connection::valid_name(name)
}

fn family_of(dir: &str) -> Family {
    if dir == STORAGE_DIR {
        Family::Storage
    } else {
        Family::Observability
    }
}

fn load<T: serde::de::DeserializeOwned>(root: &Path, dir: &str, name: &str) -> Result<T, String> {
    load_checked(root, dir, name, None).map(|(c, _)| c)
}

/// A connection file, refused when it is not tagged for `env` (when `env` is checked), with
/// the warnings about credentials written in it.
fn load_checked<T: serde::de::DeserializeOwned>(
    root: &Path,
    dir: &str,
    name: &str,
    env: Option<Option<&str>>,
) -> Result<(T, Vec<String>), String> {
    let (info, raw) = connection::load(root, family_of(dir), name)?;
    if let Some(env) = env {
        info.check_environment(env)?;
    }
    let warnings = connection::load_warnings(&info, &raw);
    // The values for the environment: its `[env.<env>]` section over the Default values
    // (ADR 0027); unchecked loads get the Default values.
    let table = connection::overlay(&raw, env.flatten());
    let cfg = T::deserialize(table).map_err(|e| format!("{}: {e}", info.path.display()))?;
    Ok((cfg, warnings))
}

/// Load `storage/<name>.toml`.
pub fn load_storage(root: &Path, name: &str) -> Result<StorageConfig, String> {
    load(root, STORAGE_DIR, name)
}

/// Load `observability/<name>.toml`.
pub fn load_observability(root: &Path, name: &str) -> Result<ObsConfig, String> {
    load(root, OBSERVABILITY_DIR, name)
}

/// Load `storage/<name>.toml` for a run in `env`: refused when the connection is tagged for
/// other environments; also returns the credential warnings.
pub fn load_storage_in(
    root: &Path,
    name: &str,
    env: Option<&str>,
) -> Result<(StorageConfig, Vec<String>), String> {
    load_checked(root, STORAGE_DIR, name, Some(env))
}

/// Load `observability/<name>.toml` for a run in `env` (see [`load_storage_in`]).
pub fn load_observability_in(
    root: &Path,
    name: &str,
    env: Option<&str>,
) -> Result<(ObsConfig, Vec<String>), String> {
    load_checked(root, OBSERVABILITY_DIR, name, Some(env))
}

/// Load `browser.toml` (missing means disabled).
pub fn load_browser(root: &Path) -> Result<BrowserConfig, String> {
    let path = root.join(BROWSER_FILE);
    match std::fs::read_to_string(&path) {
        Ok(t) => toml::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BrowserConfig::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Names of the connections in `<root>/<dir>/*.toml`, sorted.
pub fn list_names(root: &Path, dir: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root.join(dir))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            (p.extension().is_some_and(|x| x == "toml"))
                .then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .flatten()
        })
        .collect();
    v.sort();
    v
}

/// What a connection file holds, for editors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// `storage/<name>.toml`
    Storage,
    /// `observability/<name>.toml`
    Observability,
    /// `browser.toml`
    Browser,
}

/// Check that `text` is a valid file of `kind` (what a run would load) that holds no
/// credentials (they are refused on save; see [`rigel_model::connection::check_save`]).
pub fn validate(kind: FileKind, text: &str) -> Result<(), String> {
    if kind != FileKind::Browser {
        let t: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
        connection::check_save(&t)?;
    }
    match kind {
        FileKind::Storage => toml::from_str::<StorageConfig>(text).map(|_| ()),
        FileKind::Observability => toml::from_str::<ObsConfig>(text).map(|_| ()),
        FileKind::Browser => toml::from_str::<BrowserConfig>(text).map(|_| ()),
    }
    .map_err(|e| e.to_string())
}

/// A starting point for a new file of `kind`.
pub fn template(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Storage => {
            "kind = \"minio\"                       # s3 | minio | r2 | gcs\nendpoint = \"http://localhost:9000\"\nregion = \"us-east-1\"\naccess_key = \"{{MINIO_USER}}\"\nsecret_key_var = \"MINIO_SECRET\"       # name of a secret, never the value\n# allow_writes = true                # needed for pm.storage.put / delete\n"
        }
        FileKind::Observability => {
            "kind = \"loki\"                        # loki | elasticsearch | opensearch | jaeger | tempo\nurl = \"http://localhost:3100\"\n# token_var = \"LOKI_TOKEN\"\n# org_id = \"tenant-a\"\n# index = \"app-logs-*\"               # Elasticsearch / OpenSearch\n"
        }
        FileKind::Browser => {
            "enabled = true\nheadless = true\n# executable = \"/path/to/chrome\"\n# timeout_ms = 30000\n"
        }
    }
}

/// Where variables and secrets come from, plus the run's policy for the integrations.
#[derive(Clone)]
pub struct Context {
    /// Collection directory.
    pub root: PathBuf,
    /// Variable scopes for `{{var}}` interpolation.
    pub vars: VariableScopes,
    /// Keychain scope (see `rigel_secrets::scope_for_root`).
    pub scope: String,
    /// Active environment name.
    pub environment: Option<String>,
    /// Keychain (or other secret store); `None` skips it.
    pub store: Option<Arc<dyn SecretStore>>,
    /// Treat the run as production (writes need `allow_prod_writes`).
    pub production: bool,
    /// Permit writes in a production run.
    pub allow_prod_writes: bool,
    /// Run id (names the screenshot folder).
    pub run_id: String,
    /// Policy guard every outgoing URL is checked against.
    pub guard: Option<Arc<dyn SendGuard>>,
    /// Where browser screenshots go.
    pub artifacts_dir: PathBuf,
}

impl Context {
    /// Replace `{{vars}}` in `s`.
    pub fn interp(&self, s: &str) -> String {
        rigel_engine::vars::interpolate(s, &self.vars)
    }

    /// Look a secret up: variables, keychain, then `RIGEL_SECRET_<NAME>` (never a bare
    /// process variable: a collection file must not be able to name `GITHUB_TOKEN` or
    /// `AWS_SECRET_ACCESS_KEY` as its password).
    pub fn secret(&self, name: &str) -> Option<String> {
        let vars = |n: &str| {
            self.vars
                .resolve(n)
                .map(|v| rigel_engine::vars::interpolate(v, &self.vars))
        };
        rigel_secrets::lookup_named(
            &vars,
            self.store.as_deref(),
            &self.scope,
            self.environment.as_deref(),
            name,
        )
    }

    /// A required secret, with a clear error naming it.
    pub fn require_secret(&self, name: &str) -> Result<String, String> {
        self.secret(name).ok_or_else(|| {
            format!(
                "secret `{name}` not found (set it as a secret variable, in the keychain, or as \
                 an environment variable)"
            )
        })
    }

    /// Ask the policy guard about an outgoing request.
    pub fn check(&self, method: &str, url: &str) -> Result<(), String> {
        match &self.guard {
            Some(g) => g.check(method, url),
            None => Ok(()),
        }
    }

    /// Refuse writes in a production run unless the run allows them.
    pub fn check_write(&self, what: &str, allow_writes: bool) -> Result<(), String> {
        if !allow_writes {
            return Err(format!(
                "{what} is a write and this connection is read-only (set `allow_writes = true` in its file)"
            ));
        }
        if self.production && !self.allow_prod_writes {
            return Err(format!(
                "{what} is a write in a production run (pass --allow-prod-writes to permit it)"
            ));
        }
        Ok(())
    }
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("root", &self.root)
            .field("production", &self.production)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_storage_and_rejects_unknown_fields() {
        let c: StorageConfig = toml::from_str(
            "kind = \"minio\"\nendpoint = \"http://localhost:9000\"\nregion = \"us-east-1\"\nsecret_key_var = \"S\"\n",
        )
        .unwrap();
        assert_eq!(c.kind, "minio");
        assert!(!c.allow_writes);
        assert_eq!(c.max_bytes, 8 * 1024 * 1024);
        assert!(toml::from_str::<StorageConfig>("kind = \"s3\"\nsecret = \"x\"\n").is_err());
    }

    /// Only `RIGEL_SECRET_<NAME>` is read from the process environment, never a bare name.
    #[test]
    fn bare_process_variables_are_never_read_as_secrets() {
        assert!(std::env::var("PATH").is_ok_and(|v| !v.is_empty()));
        let ctx = Context {
            root: PathBuf::new(),
            vars: VariableScopes::default(),
            scope: "s".into(),
            environment: None,
            store: None,
            production: false,
            allow_prod_writes: false,
            run_id: String::new(),
            guard: None,
            artifacts_dir: PathBuf::new(),
        };
        assert_eq!(ctx.secret("PATH"), None);
        assert!(ctx.require_secret("PATH").is_err());
    }

    #[test]
    fn environment_tags_gate_storage_and_observability() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(STORAGE_DIR)).unwrap();
        std::fs::create_dir_all(dir.path().join(OBSERVABILITY_DIR)).unwrap();
        std::fs::write(
            dir.path().join("storage/uploads.toml"),
            "kind = \"minio\"\nenvironments = [\"dev\"]\nendpoint = \"{{s3_url}}\"\nsecret_key_var = \"S3_SECRET\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("observability/loki.toml"),
            "kind = \"loki\"\nurl = \"http://u:pw@loki:3100\"\n",
        )
        .unwrap();
        let (c, w) = load_storage_in(dir.path(), "uploads", Some("dev")).unwrap();
        assert_eq!(c.environments, ["dev"]);
        assert!(w.is_empty());
        let e = load_storage_in(dir.path(), "uploads", Some("prod")).unwrap_err();
        assert!(
            e.contains("uploads") && e.contains("dev") && e.contains("prod"),
            "{e}"
        );
        // Untagged connections load everywhere; a password in the URL loads with a warning.
        let (o, w) = load_observability_in(dir.path(), "loki", Some("prod")).unwrap();
        assert_eq!(o.kind, "loki");
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("password"), "{w:?}");
        assert!(!format!("{o:?}").contains("pw@"), "{o:?}");
    }

    #[test]
    fn saving_refuses_credentials() {
        assert!(
            validate(
                FileKind::Observability,
                "kind = \"loki\"\nurl = \"http://u:pw@h\"\n"
            )
            .is_err()
        );
        assert!(
            validate(
                FileKind::Observability,
                "kind = \"loki\"\nurl = \"http://h\"\n[headers]\nAuthorization = \"Bearer x\"\n"
            )
            .is_err()
        );
        assert!(
            validate(
                FileKind::Observability,
                "kind = \"loki\"\nurl = \"http://h\"\nenvironments = [\"dev\"]\n[headers]\nAuthorization = \"{{LOKI_AUTH}}\"\n"
            )
            .is_ok()
        );
        assert!(validate(FileKind::Storage, template(FileKind::Storage)).is_ok());
    }

    #[test]
    fn browser_is_off_by_default() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!load_browser(dir.path()).unwrap().enabled);
        std::fs::write(dir.path().join(BROWSER_FILE), "enabled = true\n").unwrap();
        let b = load_browser(dir.path()).unwrap();
        assert!(b.enabled && b.headless);
    }

    #[test]
    fn names_cannot_escape() {
        assert!(!valid_name("../x"));
        assert!(!valid_name(".hidden"));
        assert!(valid_name("minio"));
    }
}
