//! Import connections from a Docker Compose file (ADR 0042).
//!
//! [`load`] reads `compose.yaml` (or `docker-compose.yml`), the matching override file and
//! the `.env` next to it, and names every service Rigel knows (databases, brokers, object
//! storage). [`build`] turns one service into a connection file plus the secret it needs;
//! [`write`] saves the files and the secrets. Nothing here connects to anything, and no
//! password is ever written to a connection file: it goes to the project vault (through a
//! [`SecretSink`]) and the file names it with `password_var`.
//!
//! Reading is bounded: files over 1 MiB are refused, YAML nesting, anchors and alias
//! expansion are capped, and the process environment is never read (only `.env`).

mod build;
mod images;
#[cfg(test)]
mod tests;
mod yaml;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde_json::Value;
use thiserror::Error;

pub use build::{
    Draft, HostChoice, SecretSink, Written, build, default_name, is_service_host, name_problem,
    write,
};
pub use images::{image_name, is_local_host, product_of};
pub use yaml::{MAX_FILE_BYTES, Scrubbed, interpolate};

/// Why a compose file could not be read.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ComposeError {
    /// A file is over [`MAX_FILE_BYTES`].
    #[error("{0} is bigger than 1 MiB. Rigel does not read it.")]
    TooBig(String),
    /// Too many anchors, aliases or nesting levels.
    #[error(
        "{0} has too many YAML anchors or aliases, is nested too deeply, or its variables expand \
         to too much text. Rigel does not read it."
    )]
    Bomb(String),
    /// Not valid YAML.
    #[error("{0} is not valid YAML (at {1}).")]
    Yaml(String, String),
    /// A file could not be opened.
    #[error("Cannot read {0}: {1}")]
    Read(String, String),
    /// No `services:` map.
    #[error("{0} has no services.")]
    NoServices(String),
}

/// What a service is, among the products Rigel can connect to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    /// PostgreSQL (and PostGIS, pgvector, Timescale, Bitnami).
    Postgres,
    /// MySQL.
    Mysql,
    /// MariaDB.
    Mariadb,
    /// SQL Server (and Azure SQL Edge).
    Mssql,
    /// MongoDB.
    Mongodb,
    /// Redis and Valkey.
    Redis,
    /// DynamoDB Local.
    Dynamodb,
    /// Kafka (Bitnami, Confluent, Apache).
    Kafka,
    /// RabbitMQ.
    Rabbitmq,
    /// NATS.
    Nats,
    /// Eclipse Mosquitto (MQTT).
    Mosquitto,
    /// MinIO (S3).
    Minio,
    /// Mailpit, MailHog, smtp4dev (an SMTP catcher: host and port, no login).
    Smtp,
}

/// The group a connection belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    /// `databases/`.
    Databases,
    /// `messaging/`.
    Messaging,
    /// `storage/`.
    Storage,
}

impl Product {
    /// Name people know it by.
    pub fn label(self) -> &'static str {
        match self {
            Product::Postgres => "PostgreSQL",
            Product::Mysql => "MySQL",
            Product::Mariadb => "MariaDB",
            Product::Mssql => "SQL Server",
            Product::Mongodb => "MongoDB",
            Product::Redis => "Redis",
            Product::Dynamodb => "DynamoDB",
            Product::Kafka => "Kafka",
            Product::Rabbitmq => "RabbitMQ",
            Product::Nats => "NATS",
            Product::Mosquitto => "MQTT",
            Product::Minio => "MinIO",
            Product::Smtp => "SMTP",
        }
    }

    /// The connection `kind` written to the file.
    pub fn kind(self) -> &'static str {
        match self {
            Product::Postgres => "postgres",
            Product::Mysql => "mysql",
            // Rigel has one MySQL-protocol kind; MariaDB speaks it.
            Product::Mariadb => "mysql",
            Product::Mssql => "mssql",
            Product::Mongodb => "mongodb",
            Product::Redis => "redis",
            Product::Dynamodb => "dynamodb",
            Product::Kafka => "kafka",
            Product::Rabbitmq => "amqp",
            Product::Nats => "nats",
            Product::Mosquitto => "mqtt",
            Product::Minio => "minio",
            Product::Smtp => "smtp",
        }
    }

    /// Which group the connection goes in.
    pub fn area(self) -> Area {
        match self {
            Product::Postgres
            | Product::Mysql
            | Product::Mariadb
            | Product::Mssql
            | Product::Mongodb
            | Product::Redis
            | Product::Dynamodb => Area::Databases,
            Product::Kafka
            | Product::Rabbitmq
            | Product::Nats
            | Product::Mosquitto
            | Product::Smtp => Area::Messaging,
            Product::Minio => Area::Storage,
        }
    }

    /// Container ports the product listens on for clients, the usual one first.
    pub fn ports(self) -> &'static [u16] {
        match self {
            Product::Postgres => &[5432],
            Product::Mysql | Product::Mariadb => &[3306],
            Product::Mssql => &[1433],
            Product::Mongodb => &[27017],
            Product::Redis => &[6379],
            Product::Dynamodb => &[8000],
            Product::Kafka => &[9092, 29092, 9094],
            Product::Rabbitmq => &[5672],
            Product::Nats => &[4222],
            Product::Mosquitto => &[1883],
            Product::Minio => &[9000],
            Product::Smtp => &[1025, 25],
        }
    }

    /// Whether Rigel can make a connection of this product (every known one).
    pub fn supported(self) -> bool {
        true
    }
}

/// A text that may hold a password. Its `Debug` never shows it, and its bytes are
/// overwritten when it is dropped (best effort: see ADR 0042 for the copies out of reach).
#[derive(Clone, PartialEq, Eq)]
pub struct Redacted {
    text: String,
    /// Variables that had no value and stand in the text as `{{NAME}}`.
    unresolved: Vec<String>,
}

impl Drop for Redacted {
    fn drop(&mut self) {
        yaml::wipe(&mut self.text);
    }
}

impl Redacted {
    pub(crate) fn new(s: String) -> Self {
        Self {
            text: s,
            unresolved: Vec::new(),
        }
    }

    /// Record which of `names` (variables read without a value) appear in the text as
    /// `{{NAME}}`. Only those count as unset: a password that contains `{{` literally is
    /// kept as it is.
    pub(crate) fn mark(&mut self, names: &BTreeSet<String>) {
        self.unresolved = names
            .iter()
            .filter(|n| self.text.contains(&format!("{{{{{n}}}}}")))
            .cloned()
            .collect();
    }

    /// The text (only for writing it to the vault).
    pub fn reveal(&self) -> &str {
        &self.text
    }

    /// The variable name when the whole value is one unset `${VAR}`.
    pub fn variable(&self) -> Option<&str> {
        let n = whole_variable(&self.text)?;
        self.unresolved.iter().any(|u| u == n).then_some(n)
    }

    /// The value has an unset variable inside a longer text (it cannot be stored).
    pub fn is_partial(&self) -> bool {
        !self.unresolved.is_empty() && self.variable().is_none()
    }
}

impl std::fmt::Debug for Redacted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Redacted(..)")
    }
}

/// `{{NAME}}` as the whole text: the name.
pub fn whole_variable(s: &str) -> Option<&str> {
    let inner = s.strip_prefix("{{")?.strip_suffix("}}")?;
    (!inner.is_empty() && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(inner)
}

/// One `ports:` entry: the host side (when published) and the container side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortMap {
    /// Port on this computer; none when Docker picks one or the entry is not usable.
    pub host: Option<u16>,
    /// Port in the container.
    pub container: u16,
}

/// The address a Kafka broker tells clients to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KafkaInfo {
    /// Host of the advertised listener.
    pub advertised_host: String,
    /// Its port.
    pub advertised_port: u16,
    /// Whether this computer can find the host (`None`: not checked yet).
    pub resolves: Option<bool>,
}

/// What the compose file says about a service Rigel knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The product.
    pub product: Product,
    /// Port inside the container.
    pub container_port: u16,
    /// Port published on this computer, if any.
    pub published: Option<u16>,
    /// User name (may be `{{VAR}}`).
    pub user: Option<String>,
    /// Password (kept out of every `Debug`).
    pub password: Option<Redacted>,
    /// NATS token.
    pub token: Option<Redacted>,
    /// Database name.
    pub database: Option<String>,
    /// AMQP virtual host.
    pub vhost: Option<String>,
    /// Region (S3, DynamoDB).
    pub region: Option<String>,
    /// Kafka: the advertised listener.
    pub kafka: Option<KafkaInfo>,
    /// The login is the product's default, not in the file.
    pub default_login: bool,
    /// Things worth telling the person.
    pub notes: Vec<String>,
}

/// One service of the compose file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    /// Service name in the compose file.
    pub service: String,
    /// The image as written (variables filled in).
    pub image: String,
    /// `profiles:` of the service.
    pub profiles: Vec<String>,
    /// It has profiles and none of them is active (`COMPOSE_PROFILES`).
    pub inactive: bool,
    /// What Rigel knows about it; none for an unknown image.
    pub found: Option<Found>,
}

/// The services of a compose file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compose {
    /// The file read.
    pub file: PathBuf,
    /// Override and `.env` files read too.
    pub also_read: Vec<PathBuf>,
    /// Services in file order.
    pub services: Vec<ServiceInfo>,
    /// Things Rigel could not read faithfully.
    pub warnings: Vec<String>,
}

/// The most services read from one file.
pub(crate) const MAX_SERVICES: usize = 200;

/// Compose file names, in the order Docker looks for them.
pub const FILE_NAMES: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

/// A compose file in `dir`, or in a parent up to two levels up (a project often sits in a
/// folder of the repository).
pub fn find(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .take(3)
        .flat_map(|d| FILE_NAMES.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
}

/// The override file Docker merges with `file` (only for the default file names).
pub fn override_file(file: &Path) -> Option<PathBuf> {
    let name = file.file_name()?.to_str()?;
    let stem = if name.starts_with("docker-compose.") && FILE_NAMES.contains(&name) {
        "docker-compose.override"
    } else if FILE_NAMES.contains(&name) {
        "compose.override"
    } else {
        return None;
    };
    let dir = file.parent()?;
    ["yaml", "yml"]
        .iter()
        .map(|e| dir.join(format!("{stem}.{e}")))
        .find(|p| p.is_file())
}

fn read_capped(path: &Path) -> Result<String, ComposeError> {
    let shown = path.display().to_string();
    let f =
        std::fs::File::open(path).map_err(|e| ComposeError::Read(shown.clone(), e.to_string()))?;
    let mut text = String::new();
    f.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|e| ComposeError::Read(shown.clone(), e.to_string()))?;
    if text.len() > MAX_FILE_BYTES {
        return Err(ComposeError::TooBig(shown));
    }
    Ok(text)
}

/// Read `path` only when it, with every symlink followed, is inside `root` (the canonical
/// compose folder). A link that leads out of the folder is not read.
fn read_inside(root: &Path, path: &Path) -> Option<Result<String, ComposeError>> {
    let real = std::fs::canonicalize(path).ok()?;
    real.starts_with(root).then(|| read_capped(&real))
}

/// Which `.env` file supplies `${VAR}` values.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EnvSource {
    /// The `.env` next to the compose file, if there is one (it must stay inside that folder).
    #[default]
    Beside,
    /// No `.env` file.
    Nothing,
    /// A file the person picked, anywhere. It is read into memory only: its path is not kept
    /// in the result and not written into any message.
    File(PathBuf),
}

/// [`load_with`] with the `.env` beside the compose file.
pub fn load(file: &Path) -> Result<Compose, ComposeError> {
    load_with(file, &EnvSource::Beside)
}

/// Read the compose file at `file` with its override and the `.env` of `env` (blocking: call
/// it off the UI thread), and check which Kafka hosts this computer can find. The override,
/// a `.env` beside the file and the `env_file`s must be inside the compose file's folder once
/// symlinks are resolved; a [`EnvSource::File`] is the person's own choice and may be anywhere.
pub fn load_with(file: &Path, env: &EnvSource) -> Result<Compose, ComposeError> {
    let shown = file.display().to_string();
    let base = Scrubbed::new(read_capped(file)?);
    let dir = file.parent().unwrap_or(Path::new("."));
    let root = std::fs::canonicalize(dir)
        .map_err(|e| ComposeError::Read(dir.display().to_string(), e.to_string()))?;
    let mut also_read = Vec::new();
    let mut warnings = Vec::new();
    let mut over_text = None;
    if let Some(p) = override_file(file) {
        match read_inside(&root, &p) {
            Some(t) => {
                over_text = Some(Scrubbed::new(t?));
                also_read.push(p);
            }
            None => warnings.push(format!(
                "{} points outside the compose folder, so it was not read.",
                p.display()
            )),
        }
    }
    let mut dotenv = Scrubbed::new(String::new());
    match env {
        EnvSource::Nothing => {}
        EnvSource::File(p) => {
            // The error names no path: it could be shown or logged.
            dotenv =
                Scrubbed::new(read_capped(p).map_err(|_| {
                    ComposeError::Read("the .env file".into(), "not readable".into())
                })?);
        }
        EnvSource::Beside => {
            let env_path = dir.join(".env");
            if env_path.exists() {
                match read_inside(&root, &env_path) {
                    Some(t) => {
                        dotenv = Scrubbed::new(t?);
                        also_read.push(env_path);
                    }
                    None => warnings.push(
                        "The .env file points outside the compose folder, so it was not read."
                            .to_owned(),
                    ),
                }
            }
        }
    }
    let read_env_file = |rel: &str| -> Option<String> {
        let p = Path::new(rel);
        let safe = !p.is_absolute()
            && p.components().all(|c| {
                matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            });
        if !safe {
            return None;
        }
        read_inside(&root, &dir.join(p))?.ok()
    };
    let overrides: Vec<&str> = over_text.iter().map(|t| t.as_str()).collect();
    let mut c = parse(&shown, &base, &overrides, &dotenv, &read_env_file)?;
    c.file = file.to_owned();
    c.also_read = also_read;
    c.warnings.extend(warnings);
    c.check_hosts(&|host| {
        use std::net::ToSocketAddrs as _;
        (host, 0)
            .to_socket_addrs()
            .is_ok_and(|mut a| a.next().is_some())
    });
    Ok(c)
}

/// Read compose text (pure; `load` reads the files). `read_env_file` returns the text of an
/// `env_file` by its path in the compose file, or `None` when it cannot be read.
pub fn parse(
    name: &str,
    base: &str,
    overrides: &[&str],
    dotenv: &str,
    read_env_file: &dyn Fn(&str) -> Option<String>,
) -> Result<Compose, ComposeError> {
    let bomb = |what: &str| ComposeError::Bomb(what.to_owned());
    let unresolved = yaml::Unresolved::default();
    let mut spent = 0usize;
    let env = yaml::ScrubbedMap(
        yaml::parse_dotenv(dotenv, &mut spent, &unresolved).map_err(|_| bomb("the .env file"))?,
    );
    let mut doc = yaml::ScrubbedValue(yaml::parse_yaml(base, name)?);
    let mut services = take_services(&mut doc);
    for (i, text) in overrides.iter().enumerate() {
        let what = format!("the override file {}", i + 1);
        let mut o = yaml::ScrubbedValue(yaml::parse_yaml(text, &what)?);
        for (k, mut v) in take_services(&mut o) {
            match services.iter_mut().find(|(n, _)| *n == k) {
                Some((_, base)) => yaml::merge_service(&mut base.0, std::mem::take(&mut v.0)),
                None => services.push((k, v)),
            }
        }
    }
    if services.is_empty() {
        return Err(ComposeError::NoServices(name.to_owned()));
    }
    let mut warnings = Vec::new();
    if doc.get("include").is_some() {
        warnings.push("`include:` files are not read.".to_owned());
    }
    if services.len() > MAX_SERVICES {
        warnings.push(format!("Only the first {MAX_SERVICES} services are read."));
        services.truncate(MAX_SERVICES);
    }
    let lookup = |n: &str| {
        let v = env.get(n).cloned();
        if v.is_none() {
            unresolved.record(n);
        }
        v
    };
    let active: BTreeSet<String> = env
        .get("COMPOSE_PROFILES")
        .map(|p| {
            p.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    for (service, mut svc) in services {
        yaml::interpolate_tree(&mut svc, &lookup, &mut spent).map_err(|_| bomb(name))?;
        let info = read_service(
            service,
            &svc,
            &active,
            &lookup,
            read_env_file,
            &mut ReadState {
                spent: &mut spent,
                unresolved: &unresolved,
                warnings: &mut warnings,
            },
        )
        .map_err(|_| bomb("an env_file"))?;
        out.push(info);
    }
    Ok(Compose {
        file: PathBuf::from(name),
        also_read: Vec::new(),
        services: out,
        warnings,
    })
}

/// The `services` map of a document as `(name, normalized service)` pairs.
fn take_services(doc: &mut Value) -> Vec<(String, yaml::ScrubbedValue)> {
    let Some(Value::Object(map)) = doc.get_mut("services").map(Value::take) else {
        return Vec::new();
    };
    map.into_iter()
        .map(|(k, mut v)| {
            if v.is_null() {
                v = Value::Object(serde_json::Map::new());
            }
            yaml::normalize_service(&mut v);
            (k, yaml::ScrubbedValue(v))
        })
        .collect()
}

/// What reading the services shares: the text budget, the variables without a value and
/// the notes.
struct ReadState<'a> {
    spent: &'a mut usize,
    unresolved: &'a yaml::Unresolved,
    warnings: &'a mut Vec<String>,
}

fn read_service(
    service: String,
    svc: &Value,
    active: &BTreeSet<String>,
    lookup: &dyn Fn(&str) -> Option<String>,
    read_env_file: &dyn Fn(&str) -> Option<String>,
    st: &mut ReadState<'_>,
) -> Result<ServiceInfo, yaml::TooMuch> {
    let image = svc
        .get("image")
        .and_then(yaml::scalar_text)
        .unwrap_or_default();
    let profiles: Vec<String> = svc
        .get("profiles")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(yaml::scalar_text).collect())
        .unwrap_or_default();
    let inactive = !profiles.is_empty() && !profiles.iter().any(|p| active.contains(p));
    let mut info = ServiceInfo {
        service: service.clone(),
        image: image.clone(),
        profiles,
        inactive,
        found: None,
    };
    let Some(product) = images::product_of(&image) else {
        return Ok(info);
    };
    if svc.get("extends").is_some() {
        st.warnings
            .push(format!("`{service}` uses `extends`: it is not followed."));
    }
    // env_file first, then `environment` on top (the same order Docker uses).
    let mut env = yaml::ScrubbedMap(BTreeMap::new());
    let mut notes = Vec::new();
    if let Some(Value::Array(files)) = svc.get("env_file") {
        for f in files.iter().filter_map(Value::as_str) {
            match read_env_file(f) {
                Some(text) => {
                    let text = Scrubbed::new(text);
                    env.extend(yaml::parse_env_file(
                        &text,
                        lookup,
                        st.spent,
                        st.unresolved,
                    )?);
                }
                None => notes.push(format!("The env_file `{f}` was not read.")),
            }
        }
    }
    if let Some(Value::Object(m)) = svc.get("environment") {
        for (k, v) in m {
            if let Some(t) = yaml::scalar_text(v) {
                env.insert(k.clone(), t);
            }
        }
    }
    let mut command = svc
        .get("command")
        .map(images::command_tokens)
        .unwrap_or_default();
    let ports = images::read_ports(svc.get("ports"), &mut notes);
    let mut found = images::analyse(product, &env, &command, &ports, notes);
    command.iter_mut().for_each(yaml::wipe);
    let names = st.unresolved.names();
    for r in [found.password.as_mut(), found.token.as_mut()]
        .into_iter()
        .flatten()
    {
        r.mark(&names);
    }
    // smtp4dev listens on 25 (the others on 1025); the first guess is 1025.
    if product == Product::Smtp
        && found.published.is_none()
        && images::image_name(&image) == "rnwood/smtp4dev"
    {
        found.container_port = 25;
    }
    info.found = Some(found);
    Ok(info)
}

impl Compose {
    /// Fill in whether each Kafka broker's advertised host can be found, using `resolves`
    /// (blocking name lookups in [`load`]; a fixed answer in tests).
    pub fn check_hosts(&mut self, resolves: &dyn Fn(&str) -> bool) {
        for s in &mut self.services {
            let Some(k) = s.found.as_mut().and_then(|f| f.kafka.as_mut()) else {
                continue;
            };
            // An unset variable in the host: nothing to look up.
            if k.advertised_host.contains("{{") {
                continue;
            }
            k.resolves = Some(
                images::is_local_host(&k.advertised_host)
                    || k.advertised_host.parse::<std::net::IpAddr>().is_ok()
                    || resolves(&k.advertised_host),
            );
        }
    }
}
