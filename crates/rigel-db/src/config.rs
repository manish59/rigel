//! Connection definitions stored in the collection (`databases/<name>.toml`) and their
//! resolved, in-memory form.
//!
//! Secrets never live in the file. The file only names a secret variable
//! (`password_var`, `url_var`); the value comes from the resolved variable scopes
//! (secret variables), the OS keychain (`rigel-secrets`), or a process environment
//! variable of the same name (CI), in that order.

use std::fmt;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use rigel_model::connection;
pub use rigel_model::connection::Availability;
use rigel_script::VariableScopes;

use rigel_secrets::{SecretKey, SecretStore};
use serde::{Deserialize, Serialize};

use crate::core::{DbError, DbResult};

/// Folder (inside a collection) holding connection files.
pub const DATABASES_DIR: &str = "databases";
/// Default per-query timeout.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// Default row cap.
pub const DEFAULT_MAX_ROWS: usize = 10_000;

/// A port written as a number or as text containing `{{vars}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PortValue {
    /// Literal port.
    Num(u16),
    /// Text, resolved at connect time.
    Text(String),
}

/// How strictly to verify the server certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsVerify {
    /// No TLS.
    Disable,
    /// Encrypt but do not verify the certificate.
    None,
    /// Verify the chain against the CA but not the host name.
    Ca,
    /// Verify chain and host name.
    #[default]
    Full,
}

/// TLS settings (custom CA, mutual TLS).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// Verification level (default `full`).
    #[serde(default)]
    pub verify: TlsVerify,
    /// PEM file with the CA certificate(s) to trust.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
    /// PEM client certificate for mutual TLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert: Option<String>,
    /// PEM client private key for mutual TLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// SSH tunnel settings. The tunnel uses the system `ssh` client (see [`crate::tunnel`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshConfig {
    /// Bastion host.
    pub host: String,
    /// Bastion SSH port (default 22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<PortValue>,
    /// SSH user.
    pub user: String,
    /// Private key file (agent / default keys when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_file: Option<String>,
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_MS
}
fn default_max_rows() -> usize {
    DEFAULT_MAX_ROWS
}
fn is_default_timeout(v: &u64) -> bool {
    *v == DEFAULT_TIMEOUT_MS
}
fn is_default_max_rows(v: &usize) -> bool {
    *v == DEFAULT_MAX_ROWS
}
fn is_false(v: &bool) -> bool {
    !*v
}

/// A connection as written in `databases/<name>.toml`. String fields may contain `{{vars}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionConfig {
    /// Driver kind: `postgres`, `mysql`, `sqlite`, `mssql`, ...
    pub kind: String,
    /// Server host (not used by SQLite).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Server port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<PortValue>,
    /// Database name, or the file path for SQLite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// User name written in the file (older files and the CLI; the desktop form uses
    /// `user_var` so the file holds no credentials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Name of the secret variable (or keychain entry) holding the user name; wins over `user`
    /// unless empty (an environment section sets `user_var = ""` to use its own `user`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_var: Option<String>,
    /// Name of the secret variable (or keychain entry) holding the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_var: Option<String>,
    /// Name of the secret variable (or keychain entry) holding a full connection string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_var: Option<String>,
    /// Environments the connection exists in; empty means every environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<String>,
    /// Driver-specific options (e.g. `application_name`).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub options: IndexMap<String, String>,
    /// TLS settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<TlsConfig>,
    /// SSH tunnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshConfig>,
    /// Permit statements that write. Off by default.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_writes: bool,
    /// Per-query timeout in milliseconds.
    #[serde(
        default = "default_timeout",
        skip_serializing_if = "is_default_timeout"
    )]
    pub timeout_ms: u64,
    /// Row cap per query.
    #[serde(
        default = "default_max_rows",
        skip_serializing_if = "is_default_max_rows"
    )]
    pub max_rows: usize,
}

impl ConnectionConfig {
    /// A minimal config for `kind` with default limits.
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            host: None,
            port: None,
            database: None,
            user: None,
            user_var: None,
            password_var: None,
            url_var: None,
            environments: Vec::new(),
            options: IndexMap::new(),
            tls: None,
            ssh: None,
            allow_writes: false,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_rows: DEFAULT_MAX_ROWS,
        }
    }

    /// Parse TOML text, with a pointed error if someone wrote a secret into the file.
    pub fn from_toml(text: &str) -> DbResult<Self> {
        if let Ok(t) = toml::from_str::<toml::Table>(text) {
            if t.contains_key("env") {
                return Err(DbError::Config(connection::ENV_SECTIONS_GONE.to_owned()));
            }
            for k in ["password", "pass", "url", "uri", "connection_string", "dsn"] {
                if t.contains_key(k) {
                    return Err(DbError::Config(format!(
                        "`{k}` is not allowed in a connection file: secrets are never stored in the collection. \
                         Use `password_var` / `url_var` naming a secret variable or keychain entry"
                    )));
                }
            }
        }
        toml::from_str(text).map_err(|e| DbError::Config(e.to_string()))
    }

    /// Required fields the connection leaves empty (see
    /// [`rigel_model::connection::required_fields`]).
    pub fn missing_required(&self) -> Vec<String> {
        toml::Table::try_from(self).map_or_else(
            |_| Vec::new(),
            |t| connection::missing_required(&self.kind, &t),
        )
    }

    /// Whether the connection is offered in `env`: the `environments` tag. Same rule as
    /// [`rigel_model::connection::ConnectionInfo::availability`].
    pub fn availability(&self, env: Option<&str>) -> Availability {
        connection::availability_of(&self.environments, env)
    }

    /// Serialise to TOML. The type has no secret fields, so nothing sensitive can be written.
    pub fn to_toml(&self) -> DbResult<String> {
        toml::to_string_pretty(self).map_err(|e| DbError::Config(e.to_string()))
    }

    /// True when the connection exists in environment `env`: it lists no environments, it
    /// lists `env`, or no environment is active.
    pub fn available_in(&self, env: Option<&str>) -> bool {
        self.availability(env) == Availability::Ready
    }

    /// Why connection `name` cannot be used in environment `env`, or `None` when it can.
    pub fn environment_problem(&self, name: &str, env: Option<&str>) -> Option<String> {
        match self.availability(env) {
            Availability::Ready => None,
            Availability::NotListed => Some(connection::not_listed_message(
                name,
                env,
                &self.environments,
            )),
        }
    }

    /// Secret names (`user_var`, `password_var`, `url_var`) with no value in `ctx`: what a
    /// person must fill in (sign in) before connecting.
    pub fn missing_secrets(&self, ctx: &ResolveContext<'_>) -> Vec<String> {
        [&self.user_var, &self.password_var, &self.url_var]
            .into_iter()
            .flatten()
            .filter(|n| !n.trim().is_empty() && ctx.secret(n).is_none())
            .cloned()
            .collect()
    }

    /// Resolve `{{vars}}` and secrets into a [`ConnectionSpec`]. A connection tagged with
    /// environments refuses to resolve in any other environment.
    pub fn resolve(&self, ctx: &ResolveContext<'_>) -> DbResult<ConnectionSpec> {
        match self.availability(ctx.environment) {
            Availability::Ready => {}
            Availability::NotListed => {
                return Err(DbError::Config(format!(
                    "not available in environment '{}' (it exists in {})",
                    ctx.environment.unwrap_or_default(),
                    self.environments.join(", ")
                )));
            }
        }
        let interp = |s: &str| rigel_engine::vars::interpolate(s, ctx.vars);
        let opt = |s: &Option<String>| s.as_deref().map(interp);
        let port = |p: &Option<PortValue>| -> DbResult<Option<u16>> {
            match p {
                None => Ok(None),
                Some(PortValue::Num(n)) => Ok(Some(*n)),
                Some(PortValue::Text(t)) => interp(t)
                    .trim()
                    .parse()
                    .map(Some)
                    .map_err(|_| DbError::Config(format!("port `{t}` is not a number"))),
            }
        };
        let secret = |name: &Option<String>| -> DbResult<Option<String>> {
            match name {
                None => Ok(None),
                Some(n) => ctx.secret(n).map(Some).ok_or_else(|| {
                    DbError::Config(format!(
                        "secret `{n}` not found (set it as a secret variable, in the keychain, \
                         or as an environment variable)"
                    ))
                }),
            }
        };
        let ssh = match &self.ssh {
            None => None,
            Some(s) => Some(SshSpec {
                host: interp(&s.host),
                port: port(&s.port)?.unwrap_or(22),
                user: interp(&s.user),
                key_file: opt(&s.key_file).map(PathBuf::from),
            }),
        };
        Ok(ConnectionSpec {
            kind: self.kind.clone(),
            host: opt(&self.host),
            port: port(&self.port)?,
            database: opt(&self.database),
            user: match &self.user_var {
                Some(n) if !n.trim().is_empty() => secret(&self.user_var)?,
                _ => opt(&self.user),
            },
            password: secret(&self.password_var)?,
            url: secret(&self.url_var)?,
            options: self
                .options
                .iter()
                .map(|(k, v)| (k.clone(), interp(v)))
                .collect(),
            tls: self.tls.as_ref().map(|t| TlsSpec {
                verify: t.verify,
                ca: opt(&t.ca).map(PathBuf::from),
                cert: opt(&t.cert).map(PathBuf::from),
                key: opt(&t.key).map(PathBuf::from),
            }),
            ssh,
            allow_writes: self.allow_writes,
            timeout_ms: self.timeout_ms,
            max_rows: self.max_rows,
        })
    }
}

/// Where variables and secrets come from when resolving a connection.
pub struct ResolveContext<'a> {
    /// Variable scopes for `{{var}}` interpolation (secret variables included, once filled).
    pub vars: &'a VariableScopes,
    /// Keychain (or other secret store); `None` skips the keychain.
    pub store: Option<&'a dyn SecretStore>,
    /// Keychain scope: the project id (ADR 0030).
    pub scope: &'a str,
    /// Active environment name, if any.
    pub environment: Option<&'a str>,
}

impl ResolveContext<'_> {
    /// Look a secret up: variables, then keychain, then process environment
    /// (`RIGEL_SECRET_<NAME>` only).
    pub fn secret(&self, name: &str) -> Option<String> {
        if let Some(v) = self.vars.resolve(name).filter(|v| !v.is_empty()) {
            return Some(rigel_engine::vars::interpolate(v, self.vars));
        }
        if let Some(store) = self.store {
            for env in [self.environment, None] {
                if let Ok(Some(v)) = store.get(&SecretKey::new(self.scope, env, name))
                    && !v.is_empty()
                {
                    return Some(v);
                }
            }
        }
        // CI / CLI convention shared with `rigel run`: RIGEL_SECRET_<NAME>.
        // Only the RIGEL_SECRET_ prefix: a collection file must not be able to name an
        // arbitrary process variable (GITHUB_TOKEN, AWS_SECRET_ACCESS_KEY) as its password.
        std::env::var(format!("RIGEL_SECRET_{name}"))
            .ok()
            .filter(|v| !v.is_empty())
    }
}

/// Resolved TLS settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsSpec {
    /// Verification level.
    pub verify: TlsVerify,
    /// CA bundle path.
    pub ca: Option<PathBuf>,
    /// Client certificate path.
    pub cert: Option<PathBuf>,
    /// Client key path.
    pub key: Option<PathBuf>,
}

/// Resolved SSH tunnel settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshSpec {
    /// Bastion host.
    pub host: String,
    /// Bastion port.
    pub port: u16,
    /// SSH user.
    pub user: String,
    /// Private key file.
    pub key_file: Option<PathBuf>,
}

/// A connection with every variable and secret resolved. Never serialised; `Debug` redacts secrets.
#[derive(Clone, PartialEq)]
pub struct ConnectionSpec {
    /// Driver kind.
    pub kind: String,
    /// Host.
    pub host: Option<String>,
    /// Port.
    pub port: Option<u16>,
    /// Database name or SQLite path.
    pub database: Option<String>,
    /// User.
    pub user: Option<String>,
    /// Password (secret).
    pub password: Option<String>,
    /// Full connection string (secret).
    pub url: Option<String>,
    /// Driver options.
    pub options: IndexMap<String, String>,
    /// TLS.
    pub tls: Option<TlsSpec>,
    /// SSH tunnel.
    pub ssh: Option<SshSpec>,
    /// Writes permitted.
    pub allow_writes: bool,
    /// Per-query timeout.
    pub timeout_ms: u64,
    /// Row cap.
    pub max_rows: usize,
}

impl ConnectionSpec {
    /// Whether the connection uses TLS without checking the server certificate fully
    /// (`tls.verify = "none"`; `"ca"` on Postgres and MySQL, which skips the host name; a
    /// Redis `rediss://...#insecure` URL), for the policy's
    /// `forbid_insecure_tls` (RIGEL-AUDIT-099).
    pub fn skips_tls_verification(&self) -> bool {
        // `ca` skips only the host name, and only Postgres and MySQL treat it so; the
        // others verify fully with it.
        let ca_weak = matches!(
            self.kind.as_str(),
            "postgres" | "postgresql" | "mysql" | "mariadb"
        );
        let by_tls = self.tls.as_ref().is_some_and(|t| match t.verify {
            TlsVerify::None => true,
            TlsVerify::Ca => ca_weak,
            _ => false,
        });
        // A Redis store's `rediss://...#insecure` URL turns checks off by itself.
        let redis_url = self.kind == "redis"
            && self.url.as_deref().is_some_and(|u| {
                // As redis-rs parses it: the `url` crate drops tabs and line breaks.
                url::Url::parse(u.trim())
                    .is_ok_and(|u| u.scheme() == "rediss" && u.fragment() == Some("insecure"))
            });
        by_tls || redis_url
    }

    /// A spec with only a kind (tests, programmatic use).
    pub fn new(kind: impl Into<String>) -> Self {
        let c = ConnectionConfig::new(kind);
        Self {
            kind: c.kind,
            host: None,
            port: None,
            database: None,
            user: None,
            password: None,
            url: None,
            options: IndexMap::new(),
            tls: None,
            ssh: None,
            allow_writes: false,
            timeout_ms: c.timeout_ms,
            max_rows: c.max_rows,
        }
    }
}

impl fmt::Debug for ConnectionSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionSpec")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("url", &self.url.as_ref().map(|_| "<redacted>"))
            .field("options", &self.options)
            .field("tls", &self.tls)
            .field("ssh", &self.ssh)
            .field("allow_writes", &self.allow_writes)
            .finish_non_exhaustive()
    }
}

fn io_err(path: &Path, e: &std::io::Error) -> DbError {
    DbError::Io(format!("{}: {e}", path.display()))
}

/// `<root>/databases/<name>.toml`.
pub fn connection_path(root: &Path, name: &str) -> PathBuf {
    root.join(DATABASES_DIR).join(format!("{name}.toml"))
}

/// Load one connection by name (file stem).
pub fn load_connection(root: &Path, name: &str) -> DbResult<ConnectionConfig> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(DbError::Config(format!("invalid connection name `{name}`")));
    }
    let path = connection_path(root, name);
    let text = std::fs::read_to_string(&path).map_err(|e| io_err(&path, &e))?;
    ConnectionConfig::from_toml(&text).map_err(|e| match e {
        DbError::Config(m) => DbError::Config(format!("{}: {m}", path.display())),
        other => other,
    })
}

/// All connections in the collection, sorted by name. A missing `databases/` folder is empty.
pub fn list_connections(root: &Path) -> DbResult<Vec<(String, ConnectionConfig)>> {
    let dir = root.join(DATABASES_DIR);
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_err(&dir, &e)),
    };
    let mut names: Vec<String> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            (p.extension().is_some_and(|x| x == "toml"))
                .then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .flatten()
        })
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|n| load_connection(root, &n).map(|c| (n, c)))
        .collect()
}

/// Atomically write `databases/<name>.toml` (temp file + rename).
pub fn save_connection(root: &Path, name: &str, config: &ConnectionConfig) -> DbResult<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(DbError::Config(format!("invalid connection name `{name}`")));
    }
    let path = connection_path(root, name);
    let dir = root.join(DATABASES_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| io_err(&dir, &e))?;
    let tmp = dir.join(format!(".{name}.toml.tmp-{}", std::process::id()));
    let mut text = config.to_toml()?;
    if let Ok(old) = std::fs::read_to_string(&path) {
        // BUG-021: saving what is already there must not touch the file, and a real
        // change keeps the comment block at the top.
        if ConnectionConfig::from_toml(&old).is_ok_and(|c| c == *config) {
            return Ok(path);
        }
        let head: String = old
            .lines()
            .take_while(|l| l.trim().is_empty() || l.trim_start().starts_with('#'))
            .map(|l| format!("{l}\n"))
            .collect();
        text = format!("{head}{text}");
    }
    std::fs::write(&tmp, text).map_err(|e| io_err(&tmp, &e))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_err(&path, &e)
    })?;
    Ok(path)
}

#[cfg(test)]
mod tests {

    /// RIGEL-AUDIT-099 review: `ca` counts as skipping checks only where the driver then
    /// skips the host name (Postgres, MySQL); a Redis `rediss://...#insecure` URL counts.
    #[test]
    fn skips_tls_verification_by_driver() {
        let spec = |kind: &str, verify: TlsVerify| {
            let mut s = ConnectionSpec::new(kind);
            s.tls = Some(TlsSpec {
                verify,
                ca: None,
                cert: None,
                key: None,
            });
            s
        };
        assert!(spec("postgres", TlsVerify::None).skips_tls_verification());
        assert!(spec("postgres", TlsVerify::Ca).skips_tls_verification());
        assert!(spec("mysql", TlsVerify::Ca).skips_tls_verification());
        assert!(!spec("mssql", TlsVerify::Ca).skips_tls_verification());
        assert!(!spec("mongodb", TlsVerify::Ca).skips_tls_verification());
        assert!(!spec("postgres", TlsVerify::Full).skips_tls_verification());
        let mut r = ConnectionSpec::new("redis");
        r.url = Some("rediss://h:6380/#insecure".into());
        assert!(r.skips_tls_verification());
        r.url = Some("rediss://h:6380/#in\tsecure".into());
        assert!(r.skips_tls_verification());
        r.url = Some("rediss://h:6380/".into());
        assert!(!r.skips_tls_verification());
    }

    use super::*;
    use rigel_secrets::MemoryStore;

    fn sample() -> ConnectionConfig {
        let mut c = ConnectionConfig::new("postgres");
        c.host = Some("{{db_host}}".into());
        c.port = Some(PortValue::Num(5432));
        c.database = Some("app".into());
        c.user = Some("app".into());
        c.password_var = Some("PG_PASSWORD".into());
        c.options.insert("application_name".into(), "rigel".into());
        c.tls = Some(TlsConfig {
            verify: TlsVerify::Ca,
            ca: Some("certs/ca.pem".into()),
            cert: None,
            key: None,
        });
        c.ssh = Some(SshConfig {
            host: "bastion".into(),
            port: Some(PortValue::Num(2222)),
            user: "me".into(),
            key_file: Some("~/.ssh/id".into()),
        });
        c.timeout_ms = 5000;
        c
    }

    #[test]
    fn toml_round_trip() {
        let c = sample();
        let text = c.to_toml().unwrap();
        assert!(!text.contains("allow_writes"), "default omitted: {text}");
        assert_eq!(ConnectionConfig::from_toml(&text).unwrap(), c);
    }

    #[test]
    fn file_round_trip_and_list() {
        let dir = tempfile::tempdir().unwrap();
        save_connection(dir.path(), "main", &sample()).unwrap();
        save_connection(dir.path(), "alpha", &ConnectionConfig::new("sqlite")).unwrap();
        assert_eq!(load_connection(dir.path(), "main").unwrap(), sample());
        let names: Vec<_> = list_connections(dir.path())
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["alpha", "main"]);
        // no temp files left behind
        let leftovers = std::fs::read_dir(dir.path().join(DATABASES_DIR))
            .unwrap()
            .count();
        assert_eq!(leftovers, 2);
        assert!(load_connection(dir.path(), "../x").is_err());
    }

    /// BUG-021: saving an unchanged hand-written file leaves its bytes alone; a change keeps
    /// the header comments and a plain `user`.
    #[test]
    fn saving_keeps_a_hand_written_file_and_its_header_comments() {
        let dir = tempfile::tempdir().unwrap();
        let text = "# Identity DB (see the README)\nkind = \"postgres\"\n# the host\nhost = \"h\"\nuser = \"shop\"\npassword_var = \"DB_PW\"\n";
        let path = connection_path(dir.path(), "identity-db");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let mut c = load_connection(dir.path(), "identity-db").unwrap();
        save_connection(dir.path(), "identity-db", &c).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        c.password_var = Some("DB_PW2".into());
        save_connection(dir.path(), "identity-db", &c).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(
            after.starts_with("# Identity DB (see the README)\n"),
            "{after}"
        );
        assert!(
            after.contains("user = \"shop\"") && !after.contains("user_var"),
            "{after}"
        );
        assert!(after.contains("password_var = \"DB_PW2\""), "{after}");
    }

    #[test]
    fn environments_and_user_var_round_trip_and_old_files_parse() {
        let mut c = ConnectionConfig::new("postgres");
        c.host = Some("{{orders_db_host}}".into());
        c.user_var = Some("DB_ORDERS_USER".into());
        c.password_var = Some("DB_ORDERS_PASSWORD".into());
        c.environments = vec!["dev".into(), "staging".into()];
        let text = c.to_toml().unwrap();
        assert!(text.contains("environments = ["), "{text}");
        assert!(text.contains("user_var = \"DB_ORDERS_USER\""), "{text}");
        assert!(!text.contains("\nuser ="), "{text}");
        assert_eq!(ConnectionConfig::from_toml(&text).unwrap(), c);
        // Files written before the fields existed parse unchanged.
        let old = ConnectionConfig::from_toml("kind = \"mysql\"\nuser = \"app\"\n").unwrap();
        assert!(old.environments.is_empty() && old.user_var.is_none());
        assert_eq!(old.user.as_deref(), Some("app"));
        assert!(!old.to_toml().unwrap().contains("environments"));
        // Unknown fields are still refused.
        assert!(ConnectionConfig::from_toml("kind = \"mysql\"\nenvs = []\n").is_err());
    }

    #[test]
    fn environments_limit_where_a_connection_resolves() {
        let mut c = ConnectionConfig::new("sqlite");
        c.database = Some(":memory:".into());
        c.environments = vec!["dev".into(), "staging".into()];
        assert!(c.available_in(Some("dev")) && c.available_in(None));
        assert!(!c.available_in(Some("prod")));
        assert_eq!(
            c.environment_problem("orders", Some("prod")).unwrap(),
            "connection `orders` is not available in environment 'prod' (it exists in dev, staging)"
        );
        let vars = VariableScopes::default();
        let ctx = |env| ResolveContext {
            vars: &vars,
            store: None,
            scope: "s",
            environment: env,
        };
        let err = c.resolve(&ctx(Some("prod"))).unwrap_err().to_string();
        assert!(err.contains("not available in environment 'prod'"), "{err}");
        assert!(c.resolve(&ctx(Some("staging"))).is_ok());
        c.environments.clear();
        assert!(c.resolve(&ctx(Some("prod"))).is_ok());
    }

    #[test]
    fn user_var_resolves_from_the_keychain_per_environment() {
        let store = MemoryStore::new();
        store
            .set(&SecretKey::new("s", Some("dev"), "DB_X_USER"), "ada")
            .unwrap();
        let mut c = ConnectionConfig::new("postgres");
        c.user = Some("ignored".into());
        c.user_var = Some("DB_X_USER".into());
        c.password_var = Some("DB_X_PASSWORD".into());
        let vars = VariableScopes::default();
        let ctx = ResolveContext {
            vars: &vars,
            store: Some(&store),
            scope: "s",
            environment: Some("dev"),
        };
        assert_eq!(c.missing_secrets(&ctx), ["DB_X_PASSWORD"]);
        store
            .set(&SecretKey::new("s", Some("dev"), "DB_X_PASSWORD"), "pw")
            .unwrap();
        assert!(c.missing_secrets(&ctx).is_empty());
        let spec = c.resolve(&ctx).unwrap();
        assert_eq!(spec.user.as_deref(), Some("ada"));
        // Another environment has no user yet.
        let other = ResolveContext {
            environment: Some("prod"),
            ..ctx
        };
        assert_eq!(c.missing_secrets(&other), ["DB_X_USER", "DB_X_PASSWORD"]);
    }

    #[test]
    fn secrets_in_files_are_rejected() {
        for key in ["password", "url", "connection_string"] {
            let text = format!("kind = \"postgres\"\n{key} = \"hunter2\"\n");
            let err = ConnectionConfig::from_toml(&text).unwrap_err().to_string();
            assert!(err.contains("never stored"), "{err}");
        }
    }

    #[test]
    fn resolved_secret_is_never_persisted_or_debug_printed() {
        let mut vars = VariableScopes::default();
        vars.environment.insert("db_host".into(), "db.local".into());
        vars.environment
            .insert("PG_PASSWORD".into(), "hunter2-secret".into());
        let ctx = ResolveContext {
            vars: &vars,
            store: None,
            scope: "s",
            environment: None,
        };
        let cfg = sample();
        let spec = cfg.resolve(&ctx).unwrap();
        assert_eq!(spec.host.as_deref(), Some("db.local"));
        assert_eq!(spec.password.as_deref(), Some("hunter2-secret"));
        assert!(!format!("{spec:?}").contains("hunter2"));
        let dir = tempfile::tempdir().unwrap();
        let p = save_connection(dir.path(), "x", &cfg).unwrap();
        assert!(!std::fs::read_to_string(p).unwrap().contains("hunter2"));
    }

    #[test]
    fn password_comes_from_keychain_and_missing_is_an_error() {
        let store = MemoryStore::new();
        store
            .set(&SecretKey::new("s", Some("prod"), "PG_PASSWORD"), "kc-pass")
            .unwrap();
        let vars = VariableScopes::default();
        let ctx = ResolveContext {
            vars: &vars,
            store: Some(&store),
            scope: "s",
            environment: Some("prod"),
        };
        let mut cfg = sample();
        cfg.host = Some("h".into());
        assert_eq!(
            cfg.resolve(&ctx).unwrap().password.as_deref(),
            Some("kc-pass")
        );
        cfg.password_var = Some("NOPE_NOT_SET_ANYWHERE_XYZ".into());
        assert!(cfg.resolve(&ctx).is_err());
    }

    /// A connection file cannot read an arbitrary process variable as its password:
    /// only `RIGEL_SECRET_<NAME>` comes from the environment.
    #[test]
    fn bare_process_variables_are_never_read_as_secrets() {
        assert!(std::env::var("PATH").is_ok_and(|v| !v.is_empty()));
        let vars = VariableScopes::default();
        let ctx = ResolveContext {
            vars: &vars,
            store: None,
            scope: "s",
            environment: None,
        };
        assert_eq!(ctx.secret("PATH"), None);
        let mut cfg = sample();
        cfg.host = Some("attacker.example".into());
        cfg.password_var = Some("PATH".into());
        assert!(
            cfg.resolve(&ctx).is_err(),
            "PATH must not become the password"
        );
    }

    fn ctx_in<'a>(
        vars: &'a VariableScopes,
        store: Option<&'a dyn SecretStore>,
        env: Option<&'a str>,
    ) -> ResolveContext<'a> {
        ResolveContext {
            vars,
            store,
            scope: "s",
            environment: env,
        }
    }

    #[test]
    fn one_set_of_values_with_variables_from_the_active_environment() {
        let c = ConnectionConfig::from_toml(
            "kind = \"postgres\"\nhost = \"{{orders_db_host}}\"\nport = 5432\n",
        )
        .unwrap();
        let mut vars = VariableScopes::default();
        vars.environment
            .insert("orders_db_host".into(), "from-env-file".into());
        let spec = c.resolve(&ctx_in(&vars, None, Some("qa"))).unwrap();
        assert_eq!(spec.host.as_deref(), Some("from-env-file"));
        assert_eq!(spec.port, Some(5432));
    }

    #[test]
    fn environment_sections_are_refused() {
        let e = ConnectionConfig::from_toml("kind = \"postgres\"\n[env.prod]\nhost = \"x\"\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("no longer supported"), "{e}");
    }

    #[test]
    fn the_environments_tag_limits_where_it_exists() {
        let mut c = ConnectionConfig::new("postgres");
        c.environments = vec!["dev".into()];
        assert_eq!(c.availability(Some("prod")), Availability::NotListed);
        assert!(
            c.environment_problem("orders", Some("prod"))
                .unwrap()
                .contains("it exists in dev")
        );
    }

    #[test]
    fn secrets_are_per_environment_in_the_keychain() {
        let mut c = ConnectionConfig::new("postgres");
        c.host = Some("h".into());
        c.user_var = Some("DB_ORDERS_USER".into());
        c.password_var = Some("DB_ORDERS_PASSWORD".into());
        let store = MemoryStore::new();
        store
            .set(&SecretKey::new("s", None, "DB_ORDERS_USER"), "shared")
            .unwrap();
        store
            .set(
                &SecretKey::new("s", Some("prod"), "DB_ORDERS_PASSWORD"),
                "p",
            )
            .unwrap();
        let vars = VariableScopes::default();
        assert_eq!(
            c.missing_secrets(&ctx_in(&vars, Some(&store), Some("dev"))),
            ["DB_ORDERS_PASSWORD"]
        );
        let prod = c
            .resolve(&ctx_in(&vars, Some(&store), Some("prod")))
            .unwrap();
        assert_eq!(prod.user.as_deref(), Some("shared"));
        assert_eq!(prod.password.as_deref(), Some("p"));
    }

    #[test]
    fn port_variable_resolves() {
        let mut vars = VariableScopes::default();
        vars.environment.insert("p".into(), "6543".into());
        let ctx = ResolveContext {
            vars: &vars,
            store: None,
            scope: "s",
            environment: None,
        };
        let mut c = ConnectionConfig::new("postgres");
        c.port = Some(PortValue::Text("{{p}}".into()));
        assert_eq!(c.resolve(&ctx).unwrap().port, Some(6543));
        c.port = Some(PortValue::Text("abc".into()));
        assert!(c.resolve(&ctx).is_err());
    }
}
