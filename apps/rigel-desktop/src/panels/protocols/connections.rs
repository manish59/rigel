//! Named service connections in the protocol tabs (pure logic; the picker and the New
//! connection form are in `conn_panel.rs`).
//!
//! A connection is one file in the collection (`messaging/<name>.toml`, `storage/<name>.toml`)
//! shared through git, with no credentials in it: a `*_var` key names a secret that each person
//! fills in once ("Sign in"), stored in the OS keychain for the collection and the active
//! environment. Lists show only connections tagged for the active environment and of the kind
//! the tab works with. See `rigel_model::connection` for the file format.

use std::path::{Path, PathBuf};

use rigel_model::connection::{self, ConnectionInfo, Family};
use rigel_script::VariableScopes;
use rigel_secrets::{SecretKey, SecretStore};

/// What the tabs know about the open collection and environment.
#[derive(Clone, Debug, Default)]
pub struct Scope {
    /// Collection root (`None`: no collection open).
    pub root: Option<PathBuf>,
    /// Active environment name.
    pub env: Option<String>,
    /// The active environment is production (`rigel_model::env::is_production`).
    pub production: bool,
    /// The workspace is fully trusted (true outside a workspace).
    pub trusted: bool,
    /// Variables of the active environment.
    pub scopes: VariableScopes,
}

/// Keychain scope of a collection: its project id, else the canonical root's path hash (as
/// the CLI computes it).
pub fn secret_scope(root: &Path) -> String {
    crate::panels::env::secrets::scope_id(root)
}

/// Look a named secret up: variables, keychain (environment, then collection level), then
/// `RIGEL_SECRET_<NAME>`, the same order a run uses.
pub fn lookup(scope: &Scope, store: &dyn SecretStore, name: &str) -> Option<String> {
    let root = scope.root.as_deref()?;
    let vars = |n: &str| {
        scope
            .scopes
            .resolve(n)
            .map(|v| rigel_engine::interpolate(v, &scope.scopes))
    };
    rigel_secrets::lookup_named(
        &vars,
        Some(store),
        &secret_scope(root),
        scope.env.as_deref(),
        name,
    )
}

/// Every secret name a connection's `*_var` keys refer to (top level and nested tables).
pub fn named_secrets(t: &toml::Table) -> Vec<String> {
    let mut v = Vec::new();
    let mut walk = |t: &toml::Table| {
        for (k, x) in t {
            if k.ends_with("_var")
                && let Some(n) = x.as_str().filter(|n| !n.trim().is_empty())
            {
                v.push(n.trim().to_owned());
            }
        }
    };
    walk(t);
    for sub in t.values().filter_map(toml::Value::as_table) {
        walk(sub);
    }
    v.dedup();
    v
}

/// The named secrets nobody has filled in yet for this collection and environment.
pub fn missing_secrets(scope: &Scope, store: &dyn SecretStore, t: &toml::Table) -> Vec<String> {
    named_secrets(t)
        .into_iter()
        .filter(|n| lookup(scope, store, n).is_none())
        .collect()
}

/// Store a secret for the collection and environment ("Sign in"). Blocking (keychain).
pub fn sign_in(
    store: &dyn SecretStore,
    root: &Path,
    env: Option<&str>,
    name: &str,
    value: &str,
) -> Result<(), String> {
    if value.is_empty() {
        return Err("Enter the value first".into());
    }
    store
        .set(&SecretKey::new(secret_scope(root), env, name), value)
        .map_err(|e| e.to_string())
}

/// A connection ready to open: settings with `{{variables}}` and named secrets filled in
/// (in memory only).
#[derive(Clone)]
pub struct Resolved {
    /// Name, kind, environments, path.
    pub info: ConnectionInfo,
    /// Settings; a `password_var` has become `password`, and so on.
    pub table: toml::Table,
    /// Credential warnings about the file (it still opens).
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolved")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// Why a connection cannot be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// These named secrets are not set: the user should sign in.
    SignIn(Vec<String>),
    /// Anything else (not trusted, wrong environment, unreadable file).
    Other(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::SignIn(names) => write!(f, "sign in first ({})", names.join(", ")),
            OpenError::Other(e) => f.write_str(e),
        }
    }
}

/// Replace `{{variables}}` in every string of `t`.
pub fn interpolate(t: &mut toml::Table, scopes: &VariableScopes) {
    fn walk(v: &mut toml::Value, scopes: &VariableScopes) {
        match v {
            toml::Value::String(s) if s.contains("{{") => {
                *s = rigel_engine::interpolate(s, scopes);
            }
            toml::Value::Array(a) => a.iter_mut().for_each(|x| walk(x, scopes)),
            toml::Value::Table(t) => t.iter_mut().for_each(|(_, x)| walk(x, scopes)),
            _ => {}
        }
    }
    t.iter_mut().for_each(|(_, v)| walk(v, scopes));
}

/// Fill `*_var` keys from `get`: `password_var` becomes `password` (in memory).
pub fn fill_secrets(t: &mut toml::Table, get: &dyn Fn(&str) -> Option<String>) {
    fn fill(t: &mut toml::Table, get: &dyn Fn(&str) -> Option<String>) {
        let named: Vec<(String, String)> = t
            .iter()
            .filter_map(|(k, v)| Some((k.strip_suffix("_var")?.to_owned(), v.as_str()?.to_owned())))
            .collect();
        for (base, name) in named {
            if let Some(v) = get(&name) {
                t.insert(base, toml::Value::String(v));
            }
        }
    }
    fill(t, get);
    for (_, sub) in t.iter_mut() {
        if let Some(sub) = sub.as_table_mut() {
            fill(sub, get);
        }
    }
}

/// Open `<family>/<name>.toml` for a tab working with `kind`: refused when the collection
/// is not trusted (SEC-08), the kind differs, or the connection is not tagged for the active
/// environment; `SignIn` when a named secret is missing.
pub fn resolve(
    scope: &Scope,
    store: &dyn SecretStore,
    family: Family,
    name: &str,
    kind: &str,
) -> Result<Resolved, OpenError> {
    let root = scope
        .root
        .as_deref()
        .ok_or_else(|| OpenError::Other("Open a project first".into()))?;
    if !scope.trusted {
        return Err(OpenError::Other(
            "This project is restricted: trust it to open its saved connections (they choose \
             the host your credentials go to)"
                .into(),
        ));
    }
    let (mut info, table) = connection::load(&crate::project_ui::conns(root), family, name)
        .map_err(OpenError::Other)?;
    if family == Family::Messaging && table.get("kind").is_none() {
        // The older layout (`messaging/<kind>.toml`): the file is for the kind it is named for.
        info.kind = kind.to_owned();
    }
    if info.kind != kind {
        return Err(OpenError::Other(format!(
            "`{name}` (connections/{}/{name}.toml) is a {} connection, but this item's source is {kind}: change the item's source to `{}:<target>`, or pick a {kind} connection",
            family.dir(),
            info.kind,
            info.kind
        )));
    }
    info.check_environment(scope.env.as_deref())
        .map_err(OpenError::Other)?;
    let warnings = connection::load_warnings(&info, &table);
    // The values for the active environment: Default plus its `[env.<name>]` section
    // (ADR 0027); never another environment's.
    let raw = table;
    let mut table = connection::overlay(&raw, scope.env.as_deref());
    // Production: a connection with sections is read-only there unless that environment's
    // own section allows writes (the same rule as databases).
    if scope.production && connection::env_sections(&raw).is_ok_and(|v| !v.is_empty()) {
        let own = scope
            .env
            .as_deref()
            .and_then(|e| connection::env_section(&raw, e))
            .and_then(|s| s.get("allow_writes"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        table.insert("allow_writes".into(), toml::Value::Boolean(own));
    }
    let missing = missing_secrets(scope, store, &table);
    if !missing.is_empty() {
        return Err(OpenError::SignIn(missing));
    }
    interpolate(&mut table, &scope.scopes);
    fill_secrets(&mut table, &|n| lookup(scope, store, n));
    Ok(Resolved {
        info,
        table,
        warnings,
    })
}

/// Whether the typed confirmation matches the environment name.
pub fn confirm_matches(typed: &str, env: &str) -> bool {
    !env.is_empty() && typed.trim() == env
}

// ------------------------------------------------------------------- new form

/// Kinds the New connection form offers, per family (caption, kind).
pub fn form_kinds(family: Family) -> &'static [(&'static str, &'static str)] {
    match family {
        Family::Messaging => &[
            ("AMQP", "amqp"),
            ("Kafka", "kafka"),
            ("MQTT", "mqtt"),
            ("NATS", "nats"),
            ("Redis", "redis"),
        ],
        Family::Storage => &[
            ("S3", "s3"),
            ("MinIO", "minio"),
            ("R2", "r2"),
            ("GCS", "gcs"),
        ],
        Family::Observability => &[("Loki", "loki"), ("Jaeger", "jaeger")],
    }
}

/// Field captions of the New connection form for `kind` (address, user, password, extra);
/// an empty caption hides the field.
pub fn form_labels(kind: &str) -> [&'static str; 4] {
    match kind {
        "amqp" => [
            "URL (amqp://user@host:5672)",
            "User",
            "Password",
            "Virtual host",
        ],
        "kafka" => [
            "Brokers (host:9092,host2:9092)",
            "SASL user",
            "SASL password",
            "",
        ],
        "mqtt" => ["Host and port (host:1883)", "User", "Password", "Client id"],
        "nats" => [
            "Servers (host:4222, comma separated)",
            "User",
            "Password or token",
            "",
        ],
        "redis" => ["URL (redis://host:6379)", "ACL user", "Password", ""],
        "s3" | "minio" | "r2" | "gcs" => ["Endpoint URL", "Access key id", "Secret key", "Region"],
        _ => ["URL", "User", "Password", ""],
    }
}

/// What the New connection form holds.
#[derive(Clone, Default)]
pub struct Draft {
    /// Connection kind.
    pub kind: String,
    /// Name (file stem).
    pub name: String,
    /// Address / URL / brokers / endpoint.
    pub addr: String,
    /// User (or access key id for storage).
    pub user: String,
    /// Password, token or secret key (goes to the keychain, never the file).
    pub password: String,
    /// Extra field (vhost, client id, region).
    pub extra: String,
    /// Kafka SASL mechanism key (`plain`, `scram-sha-256`, ...; empty: none).
    pub sasl: String,
    /// TLS on.
    pub tls: bool,
    /// Storage: allow writes.
    pub allow_writes: bool,
    /// Environments it exists in (empty: all). Legacy tag; new connections use `sections`.
    pub environments: Vec<String>,
    /// Per-environment values (ADR 0027): only what differs from Default.
    pub sections: Vec<EnvDraft>,
    /// AMQP: declare the queue when it is missing (`declare = true`; off by default).
    pub declare: bool,
    /// Editing an existing file: its contents. Keys the form does not show, and named
    /// secrets left blank, are kept from it.
    pub original: Option<toml::Table>,
}

/// A field of the connection form that can differ per environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fld {
    /// Address / URL / brokers / endpoint.
    Addr,
    /// User (or access key id).
    User,
    /// Password, token or secret key.
    Password,
    /// Extra field (vhost, client id, region).
    Extra,
}

/// The collection's environments with their production flag (name or red colour), sorted.
pub fn env_tabs(root: &Path) -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> =
        std::fs::read_dir(crate::project_ui::env_dir(root).unwrap_or_default())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "toml"))
            .filter_map(|e| rigel_model::fs::load_environment(&e.path()).ok())
            .map(|e| {
                let prod = rigel_model::env::is_production_env(&e);
                (e.name, prod)
            })
            .collect();
    v.sort();
    v.dedup_by(|a, b| a.0 == b.0);
    v
}

/// The form fields a connection table shows for `kind` (address, user, extra); secrets are
/// never read back.
pub fn fields_of(kind: &str, t: &toml::Table) -> [String; 3] {
    let st = |k: &str| {
        t.get(k)
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    match kind {
        "amqp" => [st("url"), st("username"), st("vhost")],
        "redis" => [st("url"), st("username"), String::new()],
        "mqtt" => {
            let host = st("host");
            let addr = match t.get("port").and_then(toml::Value::as_integer) {
                Some(p) if !host.is_empty() => format!("{host}:{p}"),
                _ => host,
            };
            [addr, st("username"), st("client_id")]
        }
        "nats" => {
            let servers = t
                .get("servers")
                .and_then(toml::Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(toml::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            [servers, st("username"), String::new()]
        }
        "kafka" => [st("brokers"), st("sasl_username"), String::new()],
        "s3" | "minio" | "r2" | "gcs" => {
            // A `{{variable}}` access key is not a secret: it shows in the field.
            let key = st("access_key");
            let key = if connection::is_reference(&key) {
                key
            } else {
                String::new()
            };
            [st("endpoint"), key, st("region")]
        }
        _ => [st("url"), st("user"), String::new()],
    }
}

/// Keys the New/Edit connection form writes; anything else in an edited file is kept.
const MANAGED: &[&str] = &[
    "kind",
    "url",
    "username",
    "password",
    "vhost",
    "declare",
    "host",
    "port",
    "client_id",
    "servers",
    "token",
    "brokers",
    "sasl_mechanism",
    "sasl_username",
    "sasl_password",
    "endpoint",
    "region",
    "access_key",
    "secret_key",
    "allow_writes",
    "user",
    "tls",
    "env",
];

/// Credential keys the form fills from its password / user fields.
const SECRET_KEYS: &[&str] = &[
    "password",
    "token",
    "sasl_password",
    "access_key",
    "secret_key",
];

/// Keep from `old` what the form does not manage: unknown keys, the legacy `environments`
/// tag, and named secrets (`*_var`) whose field was left blank. Applies to Default and to
/// each `[env.<name>]` section.
fn keep_unmanaged(new: &mut toml::Table, old: &toml::Table) {
    fn keep(new: &mut toml::Table, old: &toml::Table, default: Option<&toml::Table>) {
        for (k, v) in old {
            let base = k.strip_suffix("_var");
            let managed =
                MANAGED.contains(&k.as_str()) || base.is_some_and(|b| MANAGED.contains(&b));
            let secret_ref = SECRET_KEYS.contains(&k.as_str())
                && v.as_str().is_some_and(connection::is_reference);
            let take = if let Some(b) = base {
                !new.contains_key(k)
                    && !new.contains_key(b)
                    && default.is_none_or(|d| d.get(k) != Some(v))
            } else if secret_ref {
                // `password = "{{PW}}"` left blank in the form: keep the reference.
                !new.contains_key(k)
                    && !new.contains_key(&format!("{k}_var"))
                    && default.is_none_or(|d| d.get(k) != Some(v))
            } else {
                !managed && !new.contains_key(k)
            };
            if take {
                new.insert(k.clone(), v.clone());
            }
        }
    }
    keep(new, old, None);
    let default = new.clone();
    for env in connection::env_sections(old).unwrap_or_default() {
        let Some(sec) = connection::env_section(old, &env) else {
            continue;
        };
        connection::add_section(new, &env);
        let mut mine = connection::env_section(new, &env)
            .cloned()
            .unwrap_or_default();
        keep(&mut mine, sec, Some(&default));
        for (k, v) in mine {
            connection::set_override(new, &env, &k, v);
        }
    }
}

/// One environment's values in the form; an empty field inherits Default's.
#[derive(Clone, Default)]
pub struct EnvDraft {
    /// Environment name.
    pub env: String,
    /// Address / URL / brokers / endpoint.
    pub addr: String,
    /// User (or access key id for storage).
    pub user: String,
    /// Password, token or secret key (keychain, for this environment).
    pub password: String,
    /// Extra field (vhost, client id, region).
    pub extra: String,
}

impl std::fmt::Debug for EnvDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvDraft")
            .field("env", &self.env)
            .field("addr", &connection::redact_url(&self.addr))
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Draft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Draft")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("addr", &connection::redact_url(&self.addr))
            .field("user", &self.user)
            .field(
                "password",
                &if self.password.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .field("environments", &self.environments)
            .field("sections", &self.sections)
            .finish_non_exhaustive()
    }
}

/// The file a draft becomes and the secrets to store (`(name, value)`), or the problem.
pub fn build(family: Family, d: &Draft) -> Result<(toml::Table, Vec<(String, String)>), String> {
    build_one(family, d, false)
}

/// [`build`]; `relaxed`: an empty address is allowed (each environment may set its own).
fn build_one(
    family: Family,
    d: &Draft,
    relaxed: bool,
) -> Result<(toml::Table, Vec<(String, String)>), String> {
    let name = d.name.trim();
    if !connection::valid_name(name) {
        return Err("Enter a name (letters, digits, - and _)".into());
    }
    let addr = d.addr.trim();
    if addr.is_empty() && !relaxed {
        return Err(format!(
            "Enter the {}",
            form_labels(&d.kind)[0].to_lowercase()
        ));
    }
    if connection::url_password(addr).is_some_and(|p| !connection::is_reference(p)) {
        return Err(
            "Remove the password from the URL and type it in the Password field: it is \
             stored securely, never in the file"
                .into(),
        );
    }
    let mut t = toml::Table::new();
    let mut secrets = Vec::new();
    let set = |t: &mut toml::Table, k: &str, v: &str| {
        if !v.trim().is_empty() {
            t.insert(k.into(), toml::Value::String(v.trim().to_owned()));
        }
    };
    t.insert("kind".into(), toml::Value::String(d.kind.clone()));
    let mut secret = |t: &mut toml::Table, key: &str, field: &str, value: &str| {
        if value.is_empty() {
            return;
        }
        if connection::is_reference(value) {
            // A {{variable}} or vault:// reference is not a credential: keep it in the file.
            t.insert(key.into(), toml::Value::String(value.to_owned()));
            return;
        }
        let var = connection::secret_name(name, field);
        t.insert(format!("{key}_var"), toml::Value::String(var.clone()));
        secrets.push((var, value.to_owned()));
    };
    match d.kind.as_str() {
        "amqp" | "redis" => {
            let scheme = if d.kind == "amqp" { "amqp" } else { "redis" };
            let url = if addr.contains("://") || addr.is_empty() {
                addr.to_owned()
            } else {
                format!("{scheme}://{addr}")
            };
            set(&mut t, "url", &url);
            set(&mut t, "username", &d.user);
            secret(&mut t, "password", "password", &d.password);
            if d.kind == "amqp" {
                set(&mut t, "vhost", &d.extra);
                if d.declare {
                    t.insert("declare".into(), toml::Value::Boolean(true));
                }
            }
        }
        "mqtt" => {
            let a = addr.split_once("://").map_or(addr, |(_, r)| r);
            match a.rsplit_once(':') {
                Some((h, p)) if p.parse::<u16>().is_ok() => {
                    set(&mut t, "host", h);
                    t.insert(
                        "port".into(),
                        toml::Value::Integer(p.parse::<i64>().unwrap_or(1883)),
                    );
                }
                _ => set(&mut t, "host", a),
            }
            set(&mut t, "username", &d.user);
            secret(&mut t, "password", "password", &d.password);
            set(&mut t, "client_id", &d.extra);
        }
        "nats" => {
            let servers: Vec<toml::Value> = addr
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| toml::Value::String(s.to_owned()))
                .collect();
            if !servers.is_empty() {
                t.insert("servers".into(), toml::Value::Array(servers));
            }
            set(&mut t, "username", &d.user);
            if d.user.trim().is_empty() {
                secret(&mut t, "token", "token", &d.password);
            } else {
                secret(&mut t, "password", "password", &d.password);
            }
        }
        "kafka" => {
            set(&mut t, "brokers", addr);
            if !d.sasl.is_empty() {
                set(&mut t, "sasl_mechanism", &d.sasl);
                set(&mut t, "sasl_username", &d.user);
                secret(&mut t, "sasl_password", "password", &d.password);
            }
        }
        "s3" | "minio" | "r2" | "gcs" => {
            set(&mut t, "endpoint", addr);
            set(&mut t, "region", &d.extra);
            secret(&mut t, "access_key", "access_key", &d.user);
            secret(&mut t, "secret_key", "secret_key", &d.password);
            if d.allow_writes {
                t.insert("allow_writes".into(), toml::Value::Boolean(true));
            }
        }
        "loki" | "jaeger" => {
            set(&mut t, "url", addr);
            set(&mut t, "user", &d.user);
            secret(&mut t, "password", "password", &d.password);
        }
        other => return Err(format!("unknown kind `{other}`")),
    }
    if d.tls && !matches!(family, Family::Storage | Family::Observability) {
        t.insert("tls".into(), toml::Value::Boolean(true));
    }
    connection::set_environments(&mut t, &d.environments);
    connection::check_save(&t)?;
    Ok((t, secrets))
}

/// A secret to store: `(environment, name, value)`; `None`: every environment that does
/// not have its own.
pub type EnvSecret = (Option<String>, String, String);

/// The file a draft with per-environment values becomes (Default values at the top,
/// `[env.<name>]` holding only what differs) and the secrets to store, each for its
/// environment. Without sections this is [`build`] with the secrets for every environment.
pub fn build_all(family: Family, d: &Draft) -> Result<(toml::Table, Vec<EnvSecret>), String> {
    if d.sections.is_empty() {
        let (mut t, secrets) = build_one(family, d, d.original.is_some())?;
        if let Some(o) = &d.original {
            keep_unmanaged(&mut t, o);
            if !t.contains_key("env") && !has_address(&t) {
                return Err(format!(
                    "Enter the {}",
                    form_labels(&d.kind)[0].to_lowercase()
                ));
            }
            connection::check_save(&t)?;
        }
        return Ok((t, secrets.into_iter().map(|(n, v)| (None, n, v)).collect()));
    }
    if d.addr.trim().is_empty() && d.sections.iter().all(|e| e.addr.trim().is_empty()) {
        return Err(format!(
            "Enter the {} (on Default, or on an environment's tab)",
            form_labels(&d.kind)[0].to_lowercase()
        ));
    }
    let (mut t, secrets) = build_one(family, d, true)?;
    let mut out: Vec<EnvSecret> = secrets
        .iter()
        .map(|(n, v)| (None, n.clone(), v.clone()))
        .collect();
    for e in &d.sections {
        let env = e.env.trim();
        if !connection::valid_name(env) {
            return Err(format!("`{env}` is not a valid environment name"));
        }
        let pick = |own: &str, def: &str| {
            if own.trim().is_empty() {
                def.to_owned()
            } else {
                own.to_owned()
            }
        };
        let mine = Draft {
            addr: pick(&e.addr, &d.addr),
            user: pick(&e.user, &d.user),
            password: pick(&e.password, &d.password),
            extra: pick(&e.extra, &d.extra),
            environments: Vec::new(),
            sections: Vec::new(),
            original: None,
            ..d.clone()
        };
        let (te, se) = build_one(family, &mine, true).map_err(|m| format!("{env}: {m}"))?;
        let mut section = toml::Table::new();
        for (k, v) in &te {
            if k != "kind" && t.get(k) != Some(v) {
                section.insert(k.clone(), v.clone());
            }
        }
        // Every secret this environment uses, its own or Default's typed one, goes to the
        // keychain for it: what the tab showed is what that environment gets.
        for (n, v) in se {
            out.push((Some(env.to_owned()), n, v));
        }
        connection::add_section(&mut t, env);
        for (k, v) in section {
            connection::set_override(&mut t, env, &k, v);
        }
    }
    if let Some(o) = &d.original {
        keep_unmanaged(&mut t, o);
    }
    connection::check_save(&t)?;
    Ok((t, out))
}

/// Whether a connection table has an address of any kind.
fn has_address(t: &toml::Table) -> bool {
    ["url", "host", "servers", "brokers", "endpoint"]
        .iter()
        .any(|k| t.contains_key(*k))
}

/// Write the draft: secrets to the keychain for each of its environments (the active one
/// when it is untagged), then the file. Blocking. On failure nothing stays half-written.
pub fn save(
    root: &Path,
    family: Family,
    d: &Draft,
    active_env: Option<&str>,
    store: &dyn SecretStore,
) -> Result<PathBuf, String> {
    let (t, secrets) = build_all(family, d)?;
    let name = d.name.trim();
    let create = d.original.is_none();
    if create
        && crate::project_ui::conns(root)
            .join(family.dir())
            .join(format!("{name}.toml"))
            .exists()
    {
        return Err(format!("A connection named `{name}` already exists"));
    }
    // Default's secrets: for the tagged environments, else the active one (each teammate
    // signs in per environment); a section's secrets for its own environment.
    let default_envs: Vec<Option<&str>> = if d.environments.is_empty() {
        vec![active_env]
    } else {
        d.environments.iter().map(|e| Some(e.as_str())).collect()
    };
    let scope = secret_scope(root);
    let mut written = Vec::new();
    for (env, var, value) in &secrets {
        let envs: Vec<Option<&str>> = match env {
            Some(e) => vec![Some(e.as_str())],
            None => default_envs.clone(),
        };
        for env in &envs {
            let key = SecretKey::new(&scope, *env, var);
            if let Err(e) = store.set(&key, value) {
                for k in &written {
                    let _ = store.delete(k);
                }
                return Err(format!("could not save the secret: {e}"));
            }
            written.push(key);
        }
    }
    match connection::save(&crate::project_ui::conns(root), family, name, &t, create) {
        Ok(p) => Ok(p),
        Err(e) => {
            for k in &written {
                let _ = store.delete(k);
            }
            Err(e)
        }
    }
}

/// The connections a picker shows for `kinds` in the active environment, and how many more
/// exist only in other environments. Kafka also lists the deprecated `kafka/*.kafka.toml`.
pub fn picker(
    root: &Path,
    family: Family,
    kinds: &[&str],
    env: Option<&str>,
) -> (Vec<Entry>, usize) {
    let all = connection::list(&crate::project_ui::conns(root), family);
    let (shown, hidden) = connection::visible(&all, kinds, env);
    let mut out: Vec<Entry> = shown
        .into_iter()
        .map(|c| Entry {
            name: c.name.clone(),
            environments: c.environments.clone(),
            legacy: false,
        })
        .collect();
    // The older layout: a messaging file named after its kind, without `kind`.
    if family == Family::Messaging && kinds.len() == 1 && kinds[0] == "kafka" {
        let mut legacy: Vec<String> =
            std::fs::read_dir(root.join(rigel_stream::config::LEGACY_DIR))
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.strip_suffix(".kafka.toml").map(str::to_owned)
                })
                .filter(|n| !out.iter().any(|e| &e.name == n))
                .collect();
        legacy.sort();
        out.extend(legacy.into_iter().map(|name| Entry {
            name,
            environments: vec![],
            legacy: true,
        }));
    }
    (out, hidden)
}

/// One connection in a picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Name.
    pub name: String,
    /// Its environments (empty: all).
    pub environments: Vec<String>,
    /// From the deprecated `kafka/` folder.
    pub legacy: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_secrets::MemoryStore;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn scope(root: &Path, env: &str) -> Scope {
        let mut scopes = VariableScopes::default();
        scopes
            .environment
            .insert("host".into(), format!("{env}.mq"));
        Scope {
            root: Some(root.to_path_buf()),
            env: Some(env.into()),
            production: false,
            trusted: true,
            scopes,
        }
    }

    #[test]
    fn picker_filters_by_kind_and_environment_and_counts_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        write(r, "connections/messaging/amqp.toml", "url = \"amqp://h\"\n");
        write(
            r,
            "connections/messaging/orders.toml",
            "kind = \"amqp\"\nenvironments = [\"dev\"]\nurl = \"amqp://h\"\n",
        );
        write(
            r,
            "connections/messaging/billing.toml",
            "kind = \"amqp\"\nenvironments = [\"prod\"]\nurl = \"amqp://h\"\n",
        );
        write(
            r,
            "connections/messaging/events.toml",
            "kind = \"kafka\"\nbrokers = \"b\"\n",
        );
        write(r, "kafka/old.kafka.toml", "brokers = \"o\"\n");
        let (shown, hidden) = picker(r, Family::Messaging, &["amqp"], Some("dev"));
        let names: Vec<&str> = shown.iter().map(|e| e.name.as_str()).collect();
        assert_eq!((names, hidden), (vec!["amqp", "orders"], 1));
        let (shown, hidden) = picker(r, Family::Messaging, &["kafka"], Some("dev"));
        let names: Vec<(&str, bool)> = shown.iter().map(|e| (e.name.as_str(), e.legacy)).collect();
        assert_eq!((names, hidden), (vec![("events", false), ("old", true)], 0));
    }

    #[test]
    fn sign_in_stores_per_collection_and_environment_then_resolves() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        write(
            r,
            "connections/messaging/orders.toml",
            "kind = \"amqp\"\nenvironments = [\"dev\"]\nurl = \"amqp://app@{{host}}:5672\"\npassword_var = \"ORDERS_PASSWORD\"\n",
        );
        let store = MemoryStore::new();
        let s = scope(r, "dev");
        assert_eq!(
            resolve(&s, &store, Family::Messaging, "orders", "amqp").unwrap_err(),
            OpenError::SignIn(vec!["ORDERS_PASSWORD".into()])
        );
        sign_in(&store, r, Some("dev"), "ORDERS_PASSWORD", "pw").unwrap();
        let ok = resolve(&s, &store, Family::Messaging, "orders", "amqp").unwrap();
        assert_eq!(ok.table["url"].as_str(), Some("amqp://app@dev.mq:5672"));
        assert_eq!(ok.table["password"].as_str(), Some("pw"));
        assert!(!format!("{ok:?}").contains("pw\""));
        // Another environment of the same collection is not signed in.
        let mut other = scope(r, "dev");
        other.env = Some("prod".into());
        assert!(matches!(
            resolve(&other, &store, Family::Messaging, "orders", "amqp"),
            Err(OpenError::Other(e)) if e.contains("prod")
        ));
        // Restricted collections never open saved connections.
        let mut untrusted = scope(r, "dev");
        untrusted.trusted = false;
        assert!(matches!(
            resolve(&untrusted, &store, Family::Messaging, "orders", "amqp"),
            Err(OpenError::Other(e)) if e.contains("restricted")
        ));
        assert!(matches!(
            resolve(&s, &store, Family::Messaging, "orders", "kafka"),
            Err(OpenError::Other(e)) if e.contains("amqp")
        ));
    }

    #[test]
    fn drafts_build_files_without_secrets() {
        let d = Draft {
            kind: "amqp".into(),
            name: "orders-rabbit".into(),
            addr: "app@{{host}}:5672".into(),
            password: "hunter2".into(),
            extra: "/orders".into(),
            environments: vec!["dev".into(), "prod".into()],
            ..Default::default()
        };
        let (t, secrets) = build(Family::Messaging, &d).unwrap();
        let text = toml::to_string(&t).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert_eq!(t["url"].as_str(), Some("amqp://app@{{host}}:5672"));
        assert_eq!(t["password_var"].as_str(), Some("ORDERS_RABBIT_PASSWORD"));
        assert_eq!(
            secrets,
            [("ORDERS_RABBIT_PASSWORD".to_owned(), "hunter2".to_owned())]
        );
        assert_eq!(connection::environments_of(&t).unwrap(), ["dev", "prod"]);
        assert!(!format!("{d:?}").contains("hunter2"));
        // A password typed into the URL is refused.
        let bad = Draft {
            addr: "amqp://app:hunter2@h".into(),
            ..d.clone()
        };
        assert!(
            build(Family::Messaging, &bad)
                .unwrap_err()
                .contains("stored securely")
        );
        // A {{variable}} password stays a reference in the file.
        let var = Draft {
            password: "{{RABBIT_PW}}".into(),
            ..d.clone()
        };
        let (t, s) = build(Family::Messaging, &var).unwrap();
        assert_eq!(t["password"].as_str(), Some("{{RABBIT_PW}}"));
        assert!(s.is_empty());
        let kafka = Draft {
            kind: "kafka".into(),
            name: "events".into(),
            addr: "b:9093".into(),
            sasl: "scram-sha-512".into(),
            user: "app".into(),
            password: "pw".into(),
            tls: true,
            ..Default::default()
        };
        let (t, _) = build(Family::Messaging, &kafka).unwrap();
        assert_eq!(t["sasl_password_var"].as_str(), Some("EVENTS_PASSWORD"));
        let p = rigel_stream::config::KafkaProfile::from_table(&t).unwrap();
        assert_eq!(p.security_protocol(), "SASL_SSL");
        let s3 = Draft {
            kind: "minio".into(),
            name: "uploads".into(),
            addr: "http://localhost:9000".into(),
            user: "AKIA".into(),
            password: "secret".into(),
            extra: "us-east-1".into(),
            ..Default::default()
        };
        let (t, secrets) = build(Family::Storage, &s3).unwrap();
        assert_eq!(secrets.len(), 2);
        rigel_integrations::config::validate(
            rigel_integrations::config::FileKind::Storage,
            &toml::to_string(&t).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn save_writes_the_file_and_the_keychain_per_environment() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new();
        let d = Draft {
            kind: "redis".into(),
            name: "cache".into(),
            addr: "localhost:6379".into(),
            password: "pw".into(),
            environments: vec!["dev".into(), "staging".into()],
            ..Default::default()
        };
        let p = save(dir.path(), Family::Messaging, &d, Some("dev"), &store).unwrap();
        assert!(!std::fs::read_to_string(&p).unwrap().contains("pw\""));
        let scope = secret_scope(dir.path());
        for env in ["dev", "staging"] {
            assert_eq!(
                store
                    .get(&SecretKey::new(&scope, Some(env), "CACHE_PASSWORD"))
                    .unwrap()
                    .as_deref(),
                Some("pw")
            );
        }
        assert!(save(dir.path(), Family::Messaging, &d, Some("dev"), &store).is_err());
    }

    #[test]
    fn typed_confirmation() {
        assert!(confirm_matches(" production ", "production"));
        assert!(!confirm_matches("prod", "production"));
        assert!(!confirm_matches("", ""));
    }
}
