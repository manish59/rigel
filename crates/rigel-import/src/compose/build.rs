//! From a service of the compose file to a connection file, its secrets and (when asked) a
//! host alias; and writing them. Passwords go to the vault, never to a file.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use rigel_model::connection::{self, Family};

use super::{Area, Found, Product, Redacted, ServiceInfo};

/// Which address the connection uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostChoice {
    /// `localhost` and the port Docker published on this computer.
    #[default]
    Localhost,
    /// The compose service name and the container port.
    ServiceName,
}

/// Where passwords go: the project vault (a fake one in tests).
pub trait SecretSink {
    /// Store a secret under `name` (project level, every environment).
    fn put(&mut self, name: &str, value: &str) -> Result<(), String>;
    /// Remove a secret that [`SecretSink::put`] stored (a later step failed).
    fn forget(&mut self, name: &str);
}

/// One connection to create.
#[derive(Debug, Clone)]
pub struct Draft {
    /// File name (without `.toml`).
    pub name: String,
    /// Group.
    pub area: Area,
    /// Connection kind.
    pub kind: &'static str,
    /// What the file will hold (no credentials).
    pub table: toml::Table,
    /// Secrets to store first: `(vault name, value)`. The value never shows in `Debug`.
    pub secrets: Vec<(String, Redacted)>,
    /// A host name to map to 127.0.0.1 in the active environment's local file.
    pub alias: Option<String>,
    /// Things the person should know.
    pub warnings: Vec<String>,
}

/// What [`write`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Written {
    /// Files created.
    pub files: Vec<PathBuf>,
    /// Host names mapped to 127.0.0.1.
    pub aliases: Vec<String>,
    /// Problems that did not stop the import (an alias that could not be written).
    pub warnings: Vec<String>,
}

fn family_of(area: Area) -> Option<Family> {
    match area {
        Area::Databases => None,
        Area::Messaging => Some(Family::Messaging),
        Area::Storage => Some(Family::Storage),
    }
}

/// Why `name` cannot be used for a new connection, or `None`. `taken` are the names that
/// exist; `others` the other names being created.
pub fn name_problem(name: &str, taken: &[String], others: &[&str]) -> Option<String> {
    let n = name.trim();
    if n.is_empty() {
        return Some("Enter a name.".into());
    }
    if !connection::valid_name(n) {
        return Some("A name cannot have slashes or colons, or start with a dot.".into());
    }
    if taken.iter().any(|t| t.eq_ignore_ascii_case(n)) {
        return Some(format!("A connection named `{n}` already exists."));
    }
    if others.iter().any(|o| o.trim().eq_ignore_ascii_case(n)) {
        return Some("Two connections cannot have the same name.".into());
    }
    None
}

/// A usable first name for a service: letters, digits, `-` and `_` only.
pub fn default_name(service: &str) -> String {
    let s: String = service
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    s.trim_start_matches(['-', '.']).to_owned()
}

fn put(t: &mut toml::Table, key: &str, v: impl Into<toml::Value>) {
    t.insert(key.to_owned(), v.into());
}

/// How a password reaches the file: a `*_var` name. A literal goes to `secrets`; `${VAR}`
/// with no value names `VAR` itself; a longer text with an unset variable cannot be stored.
fn secret_ref(
    conn: &str,
    field: &str,
    value: &Redacted,
    secrets: &mut Vec<(String, Redacted)>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    if let Some(var) = value.variable() {
        return Some(var.to_owned());
    }
    if value.is_partial() {
        warnings.push(format!(
            "The {field} has an unset variable inside longer text. Set the {field} yourself."
        ));
        return None;
    }
    let name = connection::secret_name(conn, field);
    secrets.push((name.clone(), value.clone()));
    Some(name)
}

/// Build the connection for `service`. `alias`: also map the host name that needs it (the
/// service name, or a Kafka broker's advertised host that this computer cannot find) to
/// 127.0.0.1.
pub fn build(
    service: &ServiceInfo,
    name: &str,
    host: HostChoice,
    alias: bool,
) -> Result<Draft, String> {
    let f = service
        .found
        .as_ref()
        .filter(|f| f.product.supported())
        .ok_or_else(|| format!("`{}` is not a supported service.", service.service))?;
    let (addr, port) = match host {
        HostChoice::Localhost => {
            let p = f.published.ok_or_else(|| {
                format!(
                    "`{}` has no published port, so it cannot be reached on this computer. \
                     Use the service name, or add a ports: entry to the compose file.",
                    service.service
                )
            })?;
            ("localhost".to_owned(), p)
        }
        HostChoice::ServiceName => (service.service.clone(), f.container_port),
    };
    let mut secrets = Vec::new();
    let mut warnings = Vec::new();
    let mut t = toml::Table::new();
    put(&mut t, "kind", f.product.kind());
    fill(f, name, &addr, port, &mut t, &mut secrets, &mut warnings);
    connection::check_save(&t)?;
    let kafka_alias = f
        .kafka
        .as_ref()
        .filter(|k| k.resolves == Some(false) && !k.advertised_host.contains("{{"))
        .map(|k| k.advertised_host.clone());
    let alias_host = match (host, &kafka_alias) {
        (_, Some(k)) => Some(k.clone()),
        (HostChoice::ServiceName, None) => Some(service.service.clone()),
        _ => None,
    };
    if host == HostChoice::ServiceName && port != f.published.unwrap_or(port) {
        warnings.push(format!(
            "Docker publishes this service on port {} of this computer, not {}. The alias \
             points at this computer, so use localhost unless both match.",
            f.published.unwrap_or(port),
            port
        ));
    }
    Ok(Draft {
        name: name.trim().to_owned(),
        area: f.product.area(),
        kind: f.product.kind(),
        table: t,
        secrets,
        alias: alias.then_some(alias_host).flatten(),
        warnings,
    })
}

fn fill(
    f: &Found,
    name: &str,
    host: &str,
    port: u16,
    t: &mut toml::Table,
    secrets: &mut Vec<(String, Redacted)>,
    warnings: &mut Vec<String>,
) {
    let mut pw = |field: &str, v: &Redacted, t: &mut toml::Table, key: &str| {
        if let Some(r) = secret_ref(name, field, v, secrets, warnings) {
            put(t, key, r);
        }
    };
    match f.product {
        Product::Postgres
        | Product::Mysql
        | Product::Mariadb
        | Product::Mssql
        | Product::Mongodb
        | Product::Redis => {
            put(t, "host", host);
            put(t, "port", i64::from(port));
            if let Some(d) = &f.database {
                put(t, "database", d.as_str());
            }
            if let Some(u) = &f.user {
                put(t, "user", u.as_str());
            }
            if let Some(p) = &f.password {
                pw("password", p, t, "password_var");
            }
        }
        Product::Dynamodb => {
            let mut o = toml::Table::new();
            put(&mut o, "endpoint", format!("http://{host}:{port}"));
            put(
                &mut o,
                "region",
                f.region.clone().unwrap_or_else(|| "us-east-1".to_owned()),
            );
            put(t, "options", o);
            // DynamoDB Local accepts any key; Rigel needs one to sign requests.
            put(t, "user", "local");
            let dummy = Redacted::new("local".to_owned());
            pw("password", &dummy, t, "password_var");
        }
        Product::Kafka => put(t, "brokers", format!("{host}:{port}")),
        Product::Rabbitmq => {
            put(t, "host", host);
            put(t, "port", i64::from(port));
            if let Some(u) = &f.user {
                put(t, "username", u.as_str());
            }
            if let Some(v) = &f.vhost {
                put(t, "vhost", v.as_str());
            }
            if let Some(p) = &f.password {
                pw("password", p, t, "password_var");
            }
        }
        Product::Nats => {
            put(
                t,
                "servers",
                vec![toml::Value::from(format!("{host}:{port}"))],
            );
            if let Some(u) = &f.user {
                put(t, "username", u.as_str());
            }
            if let Some(p) = &f.password {
                pw("password", p, t, "password_var");
            }
            if let Some(p) = &f.token {
                pw("token", p, t, "token_var");
            }
        }
        Product::Mosquitto => {
            put(t, "host", host);
            put(t, "port", i64::from(port));
        }
        Product::Minio => {
            put(t, "endpoint", format!("http://{host}:{port}"));
            put(
                t,
                "region",
                f.region.clone().unwrap_or_else(|| "us-east-1".to_owned()),
            );
            put(t, "path_style", true);
            if let Some(u) = &f.user {
                put(t, "access_key", u.as_str());
            }
            if let Some(p) = &f.password {
                pw("password", p, t, "secret_key_var");
            }
        }
        Product::Smtp => {}
    }
}

fn exists_anywhere(root: &Path, name: &str) -> bool {
    let file = format!("{name}.toml");
    ["databases", "messaging", "storage", "observability"]
        .iter()
        .any(|d| root.join(d).join(&file).exists())
}

/// Create the connection files and store their secrets. Every name is checked first (valid,
/// unique, not taken by a file) and nothing is written when one is not. The secrets go in
/// first; if a file then fails, the files and secrets of this call are removed again.
/// `alias_to`: the project folder and the active environment, for host aliases.
pub fn write(
    connections: &Path,
    drafts: &[Draft],
    taken: &[String],
    sink: &mut dyn SecretSink,
    alias_to: Option<(&Path, &str)>,
) -> Result<Written, String> {
    for (i, d) in drafts.iter().enumerate() {
        let others: Vec<&str> = drafts
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, o)| o.name.as_str())
            .collect();
        if let Some(p) = name_problem(&d.name, taken, &others) {
            return Err(format!("{}: {p}", d.name));
        }
        if exists_anywhere(connections, &d.name) {
            return Err(format!(
                "{}: A connection named `{}` already exists.",
                d.name, d.name
            ));
        }
    }
    let mut stored: Vec<&str> = Vec::new();
    for d in drafts {
        for (n, v) in &d.secrets {
            if let Err(e) = sink.put(n, v.reveal()) {
                stored.iter().for_each(|s| sink.forget(s));
                return Err(format!("Cannot save the secret for `{}`: {e}", d.name));
            }
            stored.push(n);
        }
    }
    let mut out = Written::default();
    for d in drafts {
        match save_one(connections, d) {
            Ok(p) => out.files.push(p),
            Err(e) => {
                out.files.iter().for_each(|p| {
                    let _ = std::fs::remove_file(p);
                });
                stored.iter().for_each(|s| sink.forget(s));
                return Err(format!("{}: {e}", d.name));
            }
        }
    }
    if let Some((root, env)) = alias_to {
        let mut seen: Vec<&str> = Vec::new();
        for host in drafts.iter().filter_map(|d| d.alias.as_deref()) {
            if seen.contains(&host) {
                continue;
            }
            seen.push(host);
            let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
            match rigel_model::hosts::add_alias_to_environment(root, env, host, ip) {
                Ok(_) => out.aliases.push(host.to_owned()),
                Err(e) => out
                    .warnings
                    .push(format!("Could not add the alias for `{host}`: {e}")),
            }
        }
    } else if drafts.iter().any(|d| d.alias.is_some()) {
        out.warnings
            .push("No environment is active, so no host alias was added.".to_owned());
    }
    Ok(out)
}

fn save_one(connections: &Path, d: &Draft) -> Result<PathBuf, String> {
    match family_of(d.area) {
        Some(family) => connection::save(connections, family, &d.name, &d.table, true),
        None => save_database(connections, &d.name, &d.table),
    }
}

/// `databases/<name>.toml`, never over an existing file.
fn save_database(root: &Path, name: &str, t: &toml::Table) -> Result<PathBuf, String> {
    use std::io::Write as _;
    if !connection::valid_name(name) {
        return Err(format!("invalid connection name `{name}`"));
    }
    connection::check_save(t)?;
    let dir = root.join("databases");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}.toml"));
    let text = toml::to_string(t).map_err(|e| e.to_string())?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("a connection named `{name}` already exists")
            } else {
                format!("{}: {e}", path.display())
            }
        })?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}
