//! Named service connections: `messaging/<name>.toml`, `storage/<name>.toml` and
//! `observability/<name>.toml` in a collection.
//!
//! A connection is created once, under one name, and is shared through git. It belongs to
//! the project, not to an environment (ADR 0038): one set of values. Values that differ per
//! environment are `{{variables}}` of the active environment. An optional
//! `environments = ["dev", "prod"]` tag limits where it exists. Files never hold
//! credentials: a `*_var` key names a secret (variables, OS keychain per collection and
//! environment, then `RIGEL_SECRET_<NAME>`), or a value is a `{{variable}}` or an external
//! reference (`vault://...`).
//!
//! The older one-file-per-kind layout (`messaging/amqp.toml`, `messaging/kafka.toml`, ...)
//! is read unchanged: a messaging file without `kind` takes its kind from its name.
//!
//! ```toml
//! # messaging/orders-rabbit.toml
//! kind = "amqp"
//! environments = ["dev", "staging"]
//! url = "amqp://app@{{rabbit_host}}:5672"
//! password_var = "ORDERS_RABBIT_PASSWORD"
//! ```

use std::path::{Path, PathBuf};

/// Messaging kinds a `messaging/` connection can have.
pub const MESSAGING_KINDS: &[&str] = &[
    "amqp",
    "kafka",
    "mqtt",
    "nats",
    "redis",
    "sqs",
    "sns",
    "pubsub",
    "servicebus",
    "smtp",
];
/// Object-storage kinds (all speak the S3 API).
pub const STORAGE_KINDS: &[&str] = &["s3", "minio", "r2", "gcs"];
/// Log and trace backends.
pub const OBSERVABILITY_KINDS: &[&str] =
    &["loki", "elasticsearch", "opensearch", "jaeger", "tempo"];

/// Keys whose value is a credential: never a literal in a connection file.
pub const SECRET_FIELDS: &[&str] = &[
    "password",
    "pass",
    "secret",
    "sasl_password",
    "key_password",
    "token",
    "oauth_token",
    "bearer_token",
    "secret_key",
    "secret_access_key",
    "session_token",
    "connection_string",
    "nkey",
];

/// Header names (in a `[headers]` table) whose value is a credential.
const SECRET_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "x-auth-token",
];

/// Keys that may hold a URL (checked for a password in the userinfo).
const URL_FIELDS: &[&str] = &["url", "address", "endpoint", "servers", "brokers"];

/// The folder a connection lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    /// `messaging/`: brokers and queues.
    Messaging,
    /// `storage/`: object storage.
    Storage,
    /// `observability/`: logs and traces.
    Observability,
}

impl Family {
    /// Every family.
    pub const ALL: [Family; 3] = [Family::Messaging, Family::Storage, Family::Observability];

    /// Folder name inside the collection.
    pub fn dir(self) -> &'static str {
        match self {
            Family::Messaging => "messaging",
            Family::Storage => "storage",
            Family::Observability => "observability",
        }
    }

    /// Kinds of this family.
    pub fn kinds(self) -> &'static [&'static str] {
        match self {
            Family::Messaging => MESSAGING_KINDS,
            Family::Storage => STORAGE_KINDS,
            Family::Observability => OBSERVABILITY_KINDS,
        }
    }

    /// The family a kind belongs to.
    pub fn of_kind(kind: &str) -> Option<Family> {
        Family::ALL.into_iter().find(|f| f.kinds().contains(&kind))
    }
}

/// One connection file, as listed (its settings are read separately).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionInfo {
    /// File stem: the name items and scripts use.
    pub name: String,
    /// Folder.
    pub family: Family,
    /// `amqp`, `kafka`, `minio`, `loki`, ... (empty when the file could not be read).
    pub kind: String,
    /// Environments it exists in; empty: all.
    pub environments: Vec<String>,
    /// Path of the file.
    pub path: PathBuf,
    /// Why the file could not be read, if it could not.
    pub error: Option<String>,
}

impl ConnectionInfo {
    /// A listing built in code (programmatic use and tests).
    pub fn new(
        name: impl Into<String>,
        family: Family,
        kind: impl Into<String>,
        environments: Vec<String>,
        path: PathBuf,
    ) -> Self {
        Self {
            name: name.into(),
            family,
            kind: kind.into(),
            environments,
            path,
            error: None,
        }
    }

    /// The listing of `t` (a parsed file): kind and tag. A file with `[env.<name>]`
    /// sections is refused (ADR 0038).
    pub fn from_table(
        name: &str,
        family: Family,
        path: PathBuf,
        t: &toml::Table,
    ) -> Result<Self, String> {
        if t.contains_key("env") {
            return Err(ENV_SECTIONS_GONE.to_owned());
        }
        let (kind, environments) = meta_of(family, name, t)?;
        Ok(Self {
            name: name.to_owned(),
            family,
            kind,
            environments,
            path,
            error: None,
        })
    }

    /// Whether the connection is offered in `env` ([`Availability::Ready`]).
    pub fn available_in(&self, env: Option<&str>) -> bool {
        self.availability(env) == Availability::Ready
    }

    /// Where the connection stands in `env`: the `environments` tag (untagged: everywhere;
    /// no active environment: allowed, ADR 0022).
    pub fn availability(&self, env: Option<&str>) -> Availability {
        availability_of(&self.environments, env)
    }

    /// Tagged, and every environment it is tagged for is production
    /// ([`crate::env::is_production`] by name).
    pub fn production_only(&self) -> bool {
        !self.environments.is_empty()
            && self
                .environments
                .iter()
                .all(|e| crate::env::is_production(e, false))
    }

    /// `Ok` when the connection may be used in `env`, else an error naming it and its
    /// environments.
    pub fn check_environment(&self, env: Option<&str>) -> Result<(), String> {
        match self.availability(env) {
            Availability::Ready => Ok(()),
            // Same wording as database connections (rigel-db `environment_problem`).
            Availability::NotListed => Err(not_listed_message(&self.name, env, &self.environments)),
        }
    }
}

/// Reject names that could leave the connection folder.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\', ':'])
        && !name.starts_with('.')
        && !name.chars().any(char::is_control)
}

/// The kind and environments a connection file declares.
pub fn meta_of(
    family: Family,
    name: &str,
    t: &toml::Table,
) -> Result<(String, Vec<String>), String> {
    let kind = match t.get("kind") {
        Some(toml::Value::String(k)) => k.trim().to_ascii_lowercase(),
        Some(_) => return Err("`kind` must be a string".into()),
        // The older layout: `messaging/<kind>.toml`.
        None if family == Family::Messaging && MESSAGING_KINDS.contains(&name) => name.to_owned(),
        None => {
            return Err(format!(
                "`kind` is missing (one of {})",
                family.kinds().join(", ")
            ));
        }
    };
    Ok((kind, environments_of(t)?))
}

/// The `environments` list of a connection file (empty when absent).
pub fn environments_of(t: &toml::Table) -> Result<Vec<String>, String> {
    match t.get("environments") {
        None => Ok(vec![]),
        Some(toml::Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "`environments` must be a list of names".to_owned())
            })
            .collect(),
        Some(_) => Err("`environments` must be a list of names, like [\"dev\", \"prod\"]".into()),
    }
}

/// Set (or, when empty, remove) the `environments` list.
pub fn set_environments(t: &mut toml::Table, envs: &[String]) {
    if envs.is_empty() {
        t.remove("environments");
    } else {
        t.insert(
            "environments".into(),
            toml::Value::Array(
                envs.iter()
                    .map(|e| toml::Value::String(e.clone()))
                    .collect(),
            ),
        );
    }
}

// ---------------------------------------------------------------- availability

/// Said when a connection file still has `[env.<name>]` sections.
pub const ENV_SECTIONS_GONE: &str = "per-environment `[env.<name>]` sections are no longer \
    supported: a connection has one set of values. Use {{variables}} of the active environment \
    for values that differ per environment";

/// Whether a connection is offered in an environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    /// Offered.
    Ready,
    /// The `environments = [..]` tag leaves this environment out.
    NotListed,
}

/// Environment names compare trimmed and case-insensitively.
pub fn same_env(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// The availability rule shared by every family and by databases (see
/// [`ConnectionInfo::availability`]).
pub fn availability_of(tagged: &[String], env: Option<&str>) -> Availability {
    if tagged.is_empty() || env.is_none_or(|e| tagged.iter().any(|x| same_env(x, e))) {
        Availability::Ready
    } else {
        Availability::NotListed
    }
}

/// Replace `{{variables}}` in every string value of `t` (nested tables and arrays too) with
/// `f`. Every kind of connection fills its values this way (ADR 0038).
pub fn interpolate_table(t: &mut toml::Table, f: &dyn Fn(&str) -> String) {
    fn walk(v: &mut toml::Value, f: &dyn Fn(&str) -> String) {
        match v {
            toml::Value::String(s) if s.contains("{{") => *s = f(s),
            toml::Value::Array(a) => a.iter_mut().for_each(|x| walk(x, f)),
            toml::Value::Table(t) => t.iter_mut().for_each(|(_, x)| walk(x, f)),
            _ => {}
        }
    }
    t.iter_mut().for_each(|(_, v)| walk(v, f));
}

/// Required fields of `kind`: each group lists alternatives, one of which must be set.
/// Kinds without a rule need nothing.
pub fn required_fields(kind: &str) -> &'static [&'static [&'static str]] {
    match kind {
        "postgres" | "mysql" | "mssql" | "mongodb" => &[&["host", "url_var"]],
        "sqlite" => &[&["database"]],
        "dynamodb" => &[&["options.region", "options.endpoint", "options.profile"]],
        "redis" => &[&["host", "url", "url_var"]],
        "amqp" => &[&["url", "host", "url_var"]],
        "kafka" => &[&["brokers"]],
        "mqtt" => &[&["host", "url"]],
        "nats" => &[&["url", "servers"]],
        "smtp" => &[&["host"]],
        "sqs" | "sns" => &[&["region", "endpoint"]],
        "pubsub" => &[&["project", "project_id"]],
        "servicebus" => &[&["namespace", "url", "connection_string_var"]],
        "s3" | "minio" | "r2" | "gcs" => &[&["endpoint", "region"]],
        "loki" | "elasticsearch" | "opensearch" | "jaeger" | "tempo" => &[&["url"]],
        _ => &[],
    }
}

/// A dotted key of `t` holds a non-empty value.
fn has_value(t: &toml::Table, dotted: &str) -> bool {
    let mut cur = t;
    let mut parts = dotted.split('.').peekable();
    while let Some(p) = parts.next() {
        let Some(v) = cur.get(p) else {
            return false;
        };
        if parts.peek().is_none() {
            return match v {
                toml::Value::String(s) => !s.trim().is_empty(),
                toml::Value::Array(a) => !a.is_empty(),
                _ => true,
            };
        }
        match v.as_table() {
            Some(sub) => cur = sub,
            None => return false,
        }
    }
    false
}

/// Required fields of `kind` that the effective values `t` leave empty (the first
/// alternative of each unmet group).
pub fn missing_required(kind: &str, t: &toml::Table) -> Vec<String> {
    required_fields(kind)
        .iter()
        .filter(|alts| !alts.iter().any(|k| has_value(t, k)))
        .map(|alts| alts[0].to_owned())
        .collect()
}

/// "connection `x` is not available in environment 'prod' (it exists in dev, staging)":
/// the tag leaves `env` out.
pub fn not_listed_message(name: &str, env: Option<&str>, listed: &[String]) -> String {
    format!(
        "connection `{name}` is not available in environment '{}' (it exists in {})",
        env.unwrap_or_default(),
        listed.join(", ")
    )
}

fn info(family: Family, name: &str, path: PathBuf, text: Result<String, String>) -> ConnectionInfo {
    let parsed = text.and_then(|t| t.parse::<toml::Table>().map_err(|e| e.to_string()));
    match parsed.and_then(|t| ConnectionInfo::from_table(name, family, path.clone(), &t)) {
        Ok(i) => i,
        Err(e) => ConnectionInfo {
            error: Some(e),
            ..ConnectionInfo::new(name, family, "", vec![], path)
        },
    }
}

/// Every connection in `<root>/<family>/*.toml`, sorted by name. Unreadable files are listed
/// with `error` set.
pub fn list(root: &Path, family: Family) -> Vec<ConnectionInfo> {
    let dir = root.join(family.dir());
    let mut v: Vec<ConnectionInfo> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "toml") || !p.is_file() {
                return None;
            }
            let name = p.file_stem()?.to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&p).map_err(|e| e.to_string());
            Some(info(family, &name, p, text))
        })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// Read `<root>/<family>/<name>.toml`: its listing and its settings.
pub fn load(
    root: &Path,
    family: Family,
    name: &str,
) -> Result<(ConnectionInfo, toml::Table), String> {
    if !valid_name(name) {
        return Err(format!("invalid connection name `{name}`"));
    }
    let path = root.join(family.dir()).join(format!("{name}.toml"));
    let text = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "no connection `{name}` in {}/ ({}: {e})",
            family.dir(),
            path.display()
        )
    })?;
    let t: toml::Table = text
        .parse()
        .map_err(|e| format!("{}: invalid TOML: {e}", path.display()))?;
    let info = ConnectionInfo::from_table(name, family, path.clone(), &t)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((info, t))
}

/// Read `<root>/<family>/<name>.toml` for use in `env`: refused when the connection is not
/// offered there (the `environments` tag).
pub fn load_in(
    root: &Path,
    family: Family,
    name: &str,
    env: Option<&str>,
) -> Result<(ConnectionInfo, toml::Table), String> {
    let (info, t) = load(root, family, name)?;
    info.check_environment(env)?;
    Ok((info, t))
}

/// What a picker shows: connections of one of `kinds` available in `env`, and how many more
/// of those kinds exist only in other environments.
pub fn visible<'a>(
    all: &'a [ConnectionInfo],
    kinds: &[&str],
    env: Option<&str>,
) -> (Vec<&'a ConnectionInfo>, usize) {
    let of_kind = all
        .iter()
        .filter(|c| c.error.is_none() && kinds.contains(&c.kind.as_str()));
    let (shown, hidden): (Vec<_>, Vec<_>) = of_kind.partition(|c| c.available_in(env));
    (shown, hidden.len())
}

// ---------------------------------------------------------------- credentials

/// Whether `v` is a reference rather than a value: a whole `{{variable}}` or an external
/// secret reference (`vault://`, `aws-sm://`, `azure-kv://`, `gcp-sm://`, `keychain://`,
/// `env://`).
pub fn is_reference(v: &str) -> bool {
    let v = v.trim();
    if v.is_empty() {
        return true;
    }
    if let Some(inner) = v.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")) {
        return !inner.contains("{{") && !inner.contains("}}");
    }
    v.split_once("://").is_some_and(|(scheme, _)| {
        matches!(
            scheme,
            "vault" | "aws-sm" | "azure-kv" | "gcp-sm" | "keychain" | "env"
        )
    })
}

/// The password in a URL's userinfo (`amqp://user:pass@host`, `redis://:pw@host`), if any.
pub fn url_password(url: &str) -> Option<&str> {
    let (_, rest) = url.trim().split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let (userinfo, _) = authority.rsplit_once('@')?;
    let (_, pw) = userinfo.split_once(':')?;
    (!pw.is_empty()).then_some(pw)
}

/// A URL with any userinfo password replaced by `***` (for display and logs).
pub fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    match authority.rsplit_once('@') {
        Some((userinfo, host)) => match userinfo.split_once(':') {
            Some((user, pw)) if !pw.is_empty() => format!("{scheme}://{user}:***@{host}{tail}"),
            _ => url.to_owned(),
        },
        None => url.to_owned(),
    }
}

/// A credential written into a connection file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Dotted key path (`password`, `sasl.password`, `url`).
    pub field: String,
    /// A URL with a password in it, rather than a secret field.
    pub in_url: bool,
}

impl Finding {
    /// What is wrong and what to write instead.
    pub fn message(&self) -> String {
        let leaf = self.field.rsplit('.').next().unwrap_or(&self.field);
        if self.in_url {
            format!(
                "`{}` has a password in the URL: keep only the user (scheme://user@host) and \
                 name the password with `password_var`",
                self.field
            )
        } else if self.field.contains("headers.") {
            format!(
                "`{}` holds a literal credential: use a {{{{variable}}}} (a secret variable of \
                 the environment) instead",
                self.field
            )
        } else {
            format!(
                "`{}` holds a literal secret: name it with `{leaf}_var = \"NAME\"` (variables, \
                 OS keychain, RIGEL_SECRET_NAME), or use a {{{{variable}}}} or vault:// reference",
                self.field
            )
        }
    }
}

fn scan_into(prefix: &str, t: &toml::Table, out: &mut Vec<Finding>) {
    for (k, v) in t {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            toml::Value::Table(sub) => scan_into(&path, sub, out),
            toml::Value::String(s)
                if SECRET_FIELDS.contains(&k.as_str())
                    || (prefix.ends_with("headers")
                        && SECRET_HEADERS.contains(&k.to_ascii_lowercase().as_str())) =>
            {
                if !is_reference(s) {
                    out.push(Finding {
                        field: path,
                        in_url: false,
                    });
                }
            }
            toml::Value::String(s) if URL_FIELDS.contains(&k.as_str()) => {
                if s.split(',')
                    .any(|u| url_password(u).is_some_and(|p| !is_reference(p)))
                {
                    out.push(Finding {
                        field: path,
                        in_url: true,
                    });
                }
            }
            toml::Value::Array(a)
                if URL_FIELDS.contains(&k.as_str())
                    && a.iter()
                        .filter_map(toml::Value::as_str)
                        .any(|u| url_password(u).is_some_and(|p| !is_reference(p))) =>
            {
                out.push(Finding {
                    field: path,
                    in_url: true,
                });
            }
            _ => {}
        }
    }
}

/// Every credential written literally into `t` (secret fields and URL passwords).
pub fn scan(t: &toml::Table) -> Vec<Finding> {
    let mut out = Vec::new();
    scan_into("", t, &mut out);
    out
}

/// Refuse to save a connection that holds a credential.
pub fn check_save(t: &toml::Table) -> Result<(), String> {
    let found = scan(t);
    if found.is_empty() {
        return Ok(());
    }
    Err(format!(
        "not saved: connection files are shared through git and must not hold credentials. {}",
        found
            .iter()
            .map(Finding::message)
            .collect::<Vec<_>>()
            .join("; ")
    ))
}

/// One warning per credential found in a loaded file (it still loads).
pub fn load_warnings(info: &ConnectionInfo, t: &toml::Table) -> Vec<String> {
    scan(t)
        .iter()
        .map(|f| format!("warning: {}: {}", info.path.display(), f.message()))
        .collect()
}

/// Validate and write `<root>/<family>/<name>.toml`. Refuses credentials, unknown kinds and,
/// with `create`, an existing file.
pub fn save(
    root: &Path,
    family: Family,
    name: &str,
    t: &toml::Table,
    create: bool,
) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err(format!(
            "invalid connection name `{name}` (no slashes, colons or leading dot)"
        ));
    }
    let (kind, _) = meta_of(family, name, t)?;
    if !family.kinds().contains(&kind.as_str()) {
        return Err(format!(
            "unknown {} kind `{kind}` (one of {})",
            family.dir(),
            family.kinds().join(", ")
        ));
    }
    check_save(t)?;
    let dir = root.join(family.dir());
    let path = dir.join(format!("{name}.toml"));
    if create && path.exists() {
        return Err(format!("a connection named `{name}` already exists"));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let text = toml::to_string(t).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// A secret name derived from a connection and field: `orders-rabbit` + `password` gives
/// `ORDERS_RABBIT_PASSWORD`.
pub fn secret_name(connection: &str, field: &str) -> String {
    format!("{connection}_{field}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(s: &str) -> toml::Table {
        s.parse().unwrap()
    }

    #[test]
    fn legacy_files_take_the_kind_from_their_name() {
        let t = table("url = \"redis://h:6379\"\n");
        assert_eq!(
            meta_of(Family::Messaging, "redis", &t).unwrap(),
            ("redis".to_owned(), vec![])
        );
        assert!(meta_of(Family::Messaging, "orders", &t).is_err());
        let t = table("kind = \"AMQP\"\nenvironments = [\"dev\", \" prod \"]\n");
        assert_eq!(
            meta_of(Family::Messaging, "orders", &t).unwrap(),
            ("amqp".to_owned(), vec!["dev".to_owned(), "prod".to_owned()])
        );
        assert!(
            meta_of(
                Family::Messaging,
                "x",
                &table("kind = \"amqp\"\nenvironments = \"dev\"\n")
            )
            .is_err()
        );
        assert!(meta_of(Family::Storage, "s3", &table("endpoint = \"x\"\n")).is_err());
    }

    #[test]
    fn environment_tags_filter_and_explain() {
        let c = ConnectionInfo::new(
            "orders-rabbit",
            Family::Messaging,
            "amqp",
            vec!["dev".into(), "staging".into()],
            PathBuf::from("messaging/orders-rabbit.toml"),
        );
        assert!(c.available_in(Some("dev")));
        assert!(c.available_in(Some("DEV")));
        assert!(!c.available_in(Some("prod")));
        assert!(c.available_in(None));
        assert!(!c.production_only());
        assert_eq!(
            c.check_environment(Some("prod")).unwrap_err(),
            "connection `orders-rabbit` is not available in environment 'prod' (it exists in dev, staging)"
        );
        let all = ConnectionInfo {
            environments: vec![],
            ..c.clone()
        };
        assert!(all.available_in(None) && all.available_in(Some("prod")));
    }

    #[test]
    fn visible_filters_by_kind_and_environment() {
        let mk = |name: &str, kind: &str, envs: &[&str]| {
            ConnectionInfo::new(
                name,
                Family::Messaging,
                kind,
                envs.iter().map(|s| (*s).to_owned()).collect(),
                PathBuf::new(),
            )
        };
        let all = vec![
            mk("amqp", "amqp", &[]),
            mk("orders-rabbit", "amqp", &["dev"]),
            mk("billing-rabbit", "amqp", &["prod"]),
            mk("kafka", "kafka", &[]),
            mk("events", "kafka", &["prod"]),
        ];
        let (shown, hidden) = visible(&all, &["amqp"], Some("dev"));
        let names: Vec<&str> = shown.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["amqp", "orders-rabbit"]);
        assert_eq!(hidden, 1);
        let (shown, hidden) = visible(&all, &["kafka"], Some("prod"));
        assert_eq!(shown.len(), 2);
        assert_eq!(hidden, 0);
    }

    #[test]
    fn list_and_load_read_both_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let m = dir.path().join("messaging");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::write(m.join("kafka.toml"), "brokers = \"h:9092\"\n").unwrap();
        std::fs::write(
            m.join("orders-rabbit.toml"),
            "kind = \"amqp\"\nenvironments = [\"dev\"]\nurl = \"amqp://app@h:5672\"\npassword_var = \"P\"\n",
        )
        .unwrap();
        std::fs::write(m.join("broken.toml"), "kind = [\n").unwrap();
        std::fs::write(m.join("notes.txt"), "x").unwrap();
        let l = list(dir.path(), Family::Messaging);
        let names: Vec<(&str, &str)> = l
            .iter()
            .map(|c| (c.name.as_str(), c.kind.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("broken", ""),
                ("kafka", "kafka"),
                ("orders-rabbit", "amqp")
            ]
        );
        assert!(l[0].error.is_some());
        let (info, t) = load(dir.path(), Family::Messaging, "orders-rabbit").unwrap();
        assert_eq!(info.environments, ["dev"]);
        assert_eq!(t["password_var"].as_str(), Some("P"));
        assert!(load(dir.path(), Family::Messaging, "../x").is_err());
        assert!(load(dir.path(), Family::Messaging, "missing").is_err());
    }

    #[test]
    fn credentials_are_found_in_fields_and_urls() {
        let t = table(
            r#"
kind = "amqp"
url = "amqp://rigel:rigel@127.0.0.1:15672"
password = "hunter2"
token = "{{TOKEN}}"
secret = "vault://kv/app#secret"
password_var = "P"
[sasl]
password = "s3"
[tls]
key_password = "{{KP}}"
[headers]
Authorization = "Bearer abc"
X-Trace = "1"
"#,
        );
        let f = scan(&t);
        let fields: Vec<(&str, bool)> = f.iter().map(|x| (x.field.as_str(), x.in_url)).collect();
        assert_eq!(
            fields,
            [
                ("headers.Authorization", false),
                ("password", false),
                ("sasl.password", false),
                ("url", true)
            ]
        );
        assert!(check_save(&t).is_err());
        assert!(
            f[1].message().contains("password_var"),
            "{}",
            f[1].message()
        );
        assert!(
            f[0].message().contains("{{variable}}"),
            "{}",
            f[0].message()
        );
    }

    #[test]
    fn user_only_userinfo_and_variable_passwords_are_fine() {
        for ok in [
            "url = \"amqp://rigel@127.0.0.1:15672\"",
            "url = \"redis://127.0.0.1:6379\"",
            "url = \"amqp://u:{{AMQP_PASSWORD}}@h\"",
            "servers = [\"nats://a:4222\", \"b:4222\"]",
            "brokers = \"a:9092,b:9092\"",
            "url = \"redis://user:@h\"",
        ] {
            assert!(scan(&table(ok)).is_empty(), "{ok}");
        }
        for bad in [
            "url = \"redis://:pw@h:6379\"",
            "url = \"mqtt://u:p@h\"",
            "servers = [\"nats://u:p@a:4222\"]",
            "address = \"amqps://u:p@h/vhost\"",
        ] {
            assert_eq!(scan(&table(bad)).len(), 1, "{bad}");
        }
    }

    #[test]
    fn redact_and_password_of_urls() {
        assert_eq!(redact_url("amqp://u:p@h:5672/v"), "amqp://u:***@h:5672/v");
        assert_eq!(redact_url("redis://:pw@h"), "redis://:***@h");
        assert_eq!(redact_url("amqp://u@h"), "amqp://u@h");
        assert_eq!(redact_url("h:9092"), "h:9092");
        assert_eq!(url_password("amqp://u:p@h/x@y"), Some("p"));
        assert_eq!(url_password("amqp://h/u:p@x"), None);
    }

    #[test]
    fn references() {
        assert!(is_reference("{{X}}"));
        assert!(is_reference(" vault://kv/a#b "));
        assert!(!is_reference("pre{{X}}"));
        assert!(!is_reference("{{a}}{{b}}"));
        assert!(!is_reference("hunter2"));
        assert!(!is_reference("https://example"));
    }

    #[test]
    fn save_refuses_credentials_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = table(
            "kind = \"amqp\"\nurl = \"amqp://app@h:5672\"\npassword_var = \"ORDERS_RABBIT_PASSWORD\"\n",
        );
        set_environments(&mut t, &["dev".into(), "prod".into()]);
        let p = save(dir.path(), Family::Messaging, "orders-rabbit", &t, true).unwrap();
        assert!(p.ends_with("messaging/orders-rabbit.toml"));
        let (info, back) = load(dir.path(), Family::Messaging, "orders-rabbit").unwrap();
        assert_eq!(back, t);
        assert_eq!(info.environments, ["dev", "prod"]);
        assert!(save(dir.path(), Family::Messaging, "orders-rabbit", &t, true).is_err());
        let mut lit = t.clone();
        lit.insert("password".into(), "rigel".into());
        let e = save(dir.path(), Family::Messaging, "x", &lit, true).unwrap_err();
        assert!(e.contains("literal secret"), "{e}");
        let mut url = t.clone();
        url.insert("url".into(), "amqp://app:pw@h".into());
        assert!(save(dir.path(), Family::Messaging, "y", &url, true).is_err());
        let bad = table("kind = \"ftp\"\n");
        assert!(save(dir.path(), Family::Messaging, "z", &bad, true).is_err());
        assert!(save(dir.path(), Family::Messaging, "a/b", &t, true).is_err());
        set_environments(&mut t, &[]);
        assert!(!t.contains_key("environments"));
    }

    #[test]
    fn the_tag_decides_where_a_connection_is_offered() {
        let t = table("url = \"redis://h:6379\"\nenvironments = [\"dev\"]\n");
        let i = ConnectionInfo::from_table("redis", Family::Messaging, PathBuf::new(), &t).unwrap();
        assert_eq!(i.availability(Some("dev")), Availability::Ready);
        assert_eq!(i.availability(Some("prod")), Availability::NotListed);
        assert_eq!(i.availability(None), Availability::Ready);
        assert!(
            i.check_environment(Some("prod"))
                .unwrap_err()
                .contains("it exists in dev")
        );
        // No tag and no required field: still offered.
        let bare = table("kind = \"amqp\"\n");
        let i = ConnectionInfo::from_table("x", Family::Messaging, PathBuf::new(), &bare).unwrap();
        assert!(i.available_in(Some("anything")));
    }

    #[test]
    fn environment_sections_are_refused() {
        let t = table("kind = \"amqp\"\nurl = \"amqp://h\"\n[env.prod]\nurl = \"amqp://p\"\n");
        let e = ConnectionInfo::from_table("x", Family::Messaging, PathBuf::new(), &t).unwrap_err();
        assert!(e.contains("no longer supported"), "{e}");
    }

    #[test]
    fn variables_fill_in_every_string_value() {
        let mut t =
            table("brokers = \"{{b}}\"\n[tls]\nca = \"{{dir}}/ca.pem\"\nhosts = [\"{{b}}\"]\n");
        interpolate_table(&mut t, &|s| {
            s.replace("{{b}}", "k:9092").replace("{{dir}}", "/c")
        });
        assert_eq!(t["brokers"].as_str(), Some("k:9092"));
        assert_eq!(t["tls"]["ca"].as_str(), Some("/c/ca.pem"));
        assert_eq!(t["tls"]["hosts"][0].as_str(), Some("k:9092"));
    }

    #[test]
    fn a_saved_connection_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let t = table("kind = \"kafka\"\nbrokers = \"localhost:9092\"\n");
        save(dir.path(), Family::Messaging, "events", &t, true).unwrap();
        let (_, back) = load(dir.path(), Family::Messaging, "events").unwrap();
        assert_eq!(back, t);
        let (_, eff) = load_in(dir.path(), Family::Messaging, "events", Some("dev")).unwrap();
        assert_eq!(eff["brokers"].as_str(), Some("localhost:9092"));
    }

    #[test]
    fn a_literal_password_in_a_nested_table_is_refused() {
        let t = table("kind = \"amqp\"\nurl = \"amqp://h\"\n[tls]\npassword = \"x\"\n");
        let f = scan(&t);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].field, "tls.password");
        assert!(check_save(&t).is_err());
    }

    #[test]
    fn secret_names() {
        assert_eq!(
            secret_name("orders-rabbit", "password"),
            "ORDERS_RABBIT_PASSWORD"
        );
        assert_eq!(secret_name("s3", "secret_key"), "S3_SECRET_KEY");
    }

    #[test]
    fn families_know_their_kinds() {
        assert_eq!(Family::of_kind("minio"), Some(Family::Storage));
        assert_eq!(Family::of_kind("kafka"), Some(Family::Messaging));
        assert_eq!(Family::of_kind("jaeger"), Some(Family::Observability));
        assert_eq!(Family::of_kind("ftp"), None);
    }
}
