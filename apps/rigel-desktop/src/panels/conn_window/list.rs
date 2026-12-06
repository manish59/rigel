//! The Connections window's grid (ADR 0027): every saved connection (`databases/`,
//! `messaging/`, `storage/`, `observability/`) of the open collection as rows, its
//! environments as columns, and for each cell whether the connection is set up there and
//! where it points. Blocking file reads; always called off the UI thread. Nothing here
//! reads the keychain or connects.

use std::path::{Path, PathBuf};

use rigel_db::ConnectionConfig;
use rigel_db::config::PortValue;
use rigel_model::connection::{self, Availability, Family};

/// The folder a connection lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Folder {
    /// `databases/`.
    Databases,
    /// `messaging/`, `storage/` or `observability/`.
    Service(Family),
}

/// An environment column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvCol {
    /// Environment name; `None`: the collection has no environments.
    pub name: Option<String>,
    /// Red / production-named.
    pub production: bool,
}

/// A connection in one environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// Set up there (ready), not listed (legacy tag), or values missing.
    pub availability: Availability,
    /// Where it points there (empty when the same as Default or unknown). Never
    /// credentials.
    pub endpoint: String,
}

/// One saved connection, as listed. Holds no credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Name (file stem).
    pub name: String,
    /// Its folder.
    pub folder: Folder,
    /// `postgres`, `kafka`, `minio`, ... (empty when the file could not be read).
    pub kind: String,
    /// Where its Default values point: `host:port`, brokers, file path. Never user names
    /// or passwords.
    pub endpoint: String,
    /// One cell per environment column.
    pub cells: Vec<Cell>,
    /// Why the file could not be read.
    pub problem: Option<String>,
}

/// The open collection's connections and environments.
#[derive(Clone, Debug, Default)]
pub struct Grid {
    /// Collection root.
    pub root: PathBuf,
    /// Display name (`rigel.toml` name, else the folder name).
    pub name: String,
    /// Fully trusted: only then do its connections connect.
    pub trusted: bool,
    /// The columns: the active environment first, then the others in file order.
    pub envs: Vec<EnvCol>,
    /// Its connections, databases first, each folder sorted by name.
    pub rows: Vec<Row>,
}

/// The grid of the collection at `root` (`trusted` as the app knows it), the active
/// environment `active` first.
pub fn load(root: &Path, trusted: bool, active: Option<&str>) -> Grid {
    let mut envs: Vec<EnvCol> = crate::panels::database::conn::load_envs(root)
        .into_iter()
        .map(|e| EnvCol {
            name: Some(e.name),
            production: e.production,
        })
        .collect();
    if let Some(a) = active
        && let Some(ix) = envs.iter().position(|e| {
            e.name
                .as_deref()
                .is_some_and(|n| connection::same_env(n, a))
        })
    {
        let e = envs.remove(ix);
        envs.insert(0, e);
    }
    if envs.is_empty() {
        envs.push(EnvCol {
            name: None,
            production: false,
        });
    }
    let rows = rows_of(root, &envs);
    Grid {
        root: root.to_path_buf(),
        name: crate::panels::database::collection_name(root),
        trusted,
        envs,
        rows,
    }
}

/// Every connection file of the collection at `root`, with a cell per column of `envs`. A
/// file that cannot be read is listed with its problem; it never hides the others.
pub fn rows_of(root: &Path, envs: &[EnvCol]) -> Vec<Row> {
    let mut out = db_rows(root, envs);
    for family in Family::ALL {
        out.extend(
            connection::list(&crate::project_ui::conns(root), family)
                .into_iter()
                .map(|c| {
                    let table = if c.error.is_none() {
                        std::fs::read_to_string(&c.path)
                            .ok()
                            .and_then(|t| t.parse::<toml::Table>().ok())
                    } else {
                        None
                    };
                    let endpoint = table.as_ref().map(service_endpoint).unwrap_or_default();
                    let cells = envs
                        .iter()
                        .map(|e| {
                            let env = e.name.as_deref();
                            let there = table
                                .as_ref()
                                .map(|t| service_endpoint(&connection::overlay(t, env)))
                                .unwrap_or_default();
                            Cell {
                                availability: c.availability(env),
                                endpoint: if there == endpoint {
                                    String::new()
                                } else {
                                    there
                                },
                            }
                        })
                        .collect();
                    Row {
                        name: c.name,
                        folder: Folder::Service(family),
                        kind: c.kind,
                        endpoint,
                        cells,
                        problem: c.error,
                    }
                }),
        );
    }
    out
}

fn db_rows(root: &Path, envs: &[EnvCol]) -> Vec<Row> {
    let dir = crate::project_ui::conns(root).join(rigel_db::config::DATABASES_DIR);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml") && p.is_file())
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(
            |name| match rigel_db::load_connection(&crate::project_ui::conns(root), &name) {
                Ok(c) => {
                    let endpoint = db_endpoint(&c);
                    let cells = envs
                        .iter()
                        .map(|e| {
                            let env = e.name.as_deref();
                            let there = c.for_env(env).map(|x| db_endpoint(&x)).unwrap_or_default();
                            Cell {
                                availability: c.availability(env),
                                endpoint: if there == endpoint {
                                    String::new()
                                } else {
                                    there
                                },
                            }
                        })
                        .collect();
                    Row {
                        endpoint,
                        kind: c.kind,
                        cells,
                        name,
                        folder: Folder::Databases,
                        problem: None,
                    }
                }
                Err(e) => Row {
                    name,
                    folder: Folder::Databases,
                    kind: String::new(),
                    endpoint: String::new(),
                    cells: envs
                        .iter()
                        .map(|_| Cell {
                            availability: Availability::NotSetUp,
                            endpoint: String::new(),
                        })
                        .collect(),
                    problem: Some(e.to_string()),
                },
            },
        )
        .collect()
}

/// Where a database connection points: `host:port`, the SQLite file, or the AWS endpoint.
pub fn db_endpoint(c: &ConnectionConfig) -> String {
    let opt = |k: &str| c.options.get(k).filter(|v| !v.trim().is_empty()).cloned();
    match c.kind.as_str() {
        "sqlite" => c.database.clone().unwrap_or_default(),
        "dynamodb" => opt("endpoint")
            .map(|e| authority(&e))
            .or_else(|| opt("region").map(|r| format!("AWS {r}")))
            .unwrap_or_else(|| "AWS".into()),
        _ => {
            let host = c.host.clone().filter(|h| !h.trim().is_empty());
            let Some(host) = host else {
                return if c.url_var.is_some() {
                    "connection URL in the keychain".into()
                } else {
                    String::new()
                };
            };
            let port = match &c.port {
                Some(PortValue::Num(n)) => Some(n.to_string()),
                Some(PortValue::Text(t)) if !t.trim().is_empty() => Some(t.clone()),
                _ => crate::panels::database::model::default_port(&c.kind).map(|p| p.to_string()),
            };
            match port {
                Some(p) => format!("{host}:{p}"),
                None => host,
            }
        }
    }
}

/// `host:port` of a URL: no scheme, no user or password, no path.
pub fn authority(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    auth.rsplit_once('@').map_or(auth, |(_, h)| h).to_owned()
}

/// Where a messaging, storage or observability connection points.
pub fn service_endpoint(t: &toml::Table) -> String {
    let list = |v: &toml::Value| -> Option<String> {
        let parts: Vec<String> = match v {
            toml::Value::String(s) => s.split(',').map(authority).collect(),
            toml::Value::Array(a) => a.iter().filter_map(|x| x.as_str()).map(authority).collect(),
            _ => return None,
        };
        let parts: Vec<String> = parts.into_iter().filter(|p| !p.is_empty()).collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    };
    for k in ["url", "endpoint", "address"] {
        if let Some(s) = t.get(k).and_then(toml::Value::as_str)
            && !s.trim().is_empty()
        {
            return authority(s);
        }
    }
    for k in ["brokers", "servers", "bootstrap_servers"] {
        if let Some(s) = t.get(k).and_then(list) {
            return s;
        }
    }
    if let Some(h) = t.get("host").and_then(toml::Value::as_str) {
        return match t.get("port").and_then(toml::Value::as_integer) {
            Some(p) => format!("{h}:{p}"),
            None => h.to_owned(),
        };
    }
    for k in ["queue_url", "topic_arn", "namespace", "project"] {
        if let Some(s) = t.get(k).and_then(toml::Value::as_str) {
            return authority(s);
        }
    }
    t.get("region")
        .and_then(toml::Value::as_str)
        .map(|r| format!("region {r}"))
        .unwrap_or_default()
}

/// Display name of a kind (`PostgreSQL`, `Kafka`, `MinIO`, ...).
pub fn kind_label(kind: &str) -> String {
    if let Some((_, l, _)) = crate::panels::database::model::KINDS
        .iter()
        .find(|(k, _, _)| *k == kind)
    {
        return (*l).to_owned();
    }
    let known = match kind {
        "amqp" => "AMQP",
        "kafka" => "Kafka",
        "mqtt" => "MQTT",
        "nats" => "NATS",
        "sqs" => "SQS",
        "sns" => "SNS",
        "pubsub" => "Pub/Sub",
        "servicebus" => "Service Bus",
        "s3" => "S3",
        "minio" => "MinIO",
        "r2" => "R2",
        "gcs" => "GCS",
        "loki" => "Loki",
        "jaeger" => "Jaeger",
        "tempo" => "Tempo",
        "elasticsearch" => "Elasticsearch",
        "opensearch" => "OpenSearch",
        "" => "Unreadable",
        other => other,
    };
    known.to_owned()
}

/// Whether the app can test this kind of connection (connect, ping, close).
pub fn testable(folder: Folder, kind: &str) -> bool {
    match folder {
        Folder::Databases => crate::panels::database::model::is_db_kind(kind),
        Folder::Service(Family::Messaging) => {
            matches!(kind, "kafka" | "redis" | "mqtt" | "amqp" | "nats")
        }
        Folder::Service(Family::Storage) => true,
        Folder::Service(Family::Observability) => matches!(kind, "loki" | "jaeger"),
    }
}
