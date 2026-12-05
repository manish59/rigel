//! The Connections window's list: every saved connection (`databases/`, `messaging/`,
//! `storage/`, `observability/`) of the open collection and the recent ones, grouped by
//! collection. Blocking file reads; always called off the UI thread. Nothing here reads the
//! keychain or connects.

use std::path::{Path, PathBuf};

use rigel_db::ConnectionConfig;
use rigel_db::config::PortValue;
use rigel_model::connection::{self, Family};

/// The folder a connection lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Folder {
    /// `databases/`.
    Databases,
    /// `messaging/`, `storage/` or `observability/`.
    Service(Family),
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
    /// Where it connects: `host:port`, brokers, file path. Never user names or passwords.
    pub endpoint: String,
    /// Environments it exists in (empty: all).
    pub environments: Vec<String>,
    /// Why the file could not be read.
    pub problem: Option<String>,
}

/// The connections of one collection.
#[derive(Clone, Debug)]
pub struct Group {
    /// Collection root.
    pub root: PathBuf,
    /// Display name (`rigel.toml` name, else the folder name).
    pub name: String,
    /// The collection open in the window.
    pub current: bool,
    /// Fully trusted: only then do its connections connect.
    pub trusted: bool,
    /// Its connections, databases first, each folder sorted by name.
    pub rows: Vec<Row>,
}

fn canon(p: &Path) -> PathBuf {
    rigel_model::portable::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The groups to show: `current` (root and its trust) first, then each of `others` that is
/// a collection with at least one connection. Duplicates and missing folders are skipped;
/// `trusted` answers for the other collections.
pub fn load(
    current: Option<(&Path, bool)>,
    others: &[PathBuf],
    trusted: &dyn Fn(&Path) -> bool,
) -> Vec<Group> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    if let Some((root, ok)) = current {
        seen.push(canon(root));
        out.push(Group {
            root: root.to_path_buf(),
            name: crate::panels::database::collection_name(root),
            current: true,
            trusted: ok,
            rows: rows_of(root),
        });
    }
    for root in others {
        let c = canon(root);
        if seen.contains(&c) || !root.join(rigel_model::fs::COLLECTION_FILE).is_file() {
            continue;
        }
        seen.push(c);
        let rows = rows_of(root);
        if rows.is_empty() {
            continue;
        }
        out.push(Group {
            root: root.clone(),
            name: crate::panels::database::collection_name(root),
            current: false,
            trusted: trusted(root),
            rows,
        });
    }
    out
}

/// Every connection file of the collection at `root`. A file that cannot be read is listed
/// with its problem; it never hides the others.
pub fn rows_of(root: &Path) -> Vec<Row> {
    let mut out = db_rows(root);
    for family in Family::ALL {
        out.extend(connection::list(root, family).into_iter().map(|c| {
            let endpoint = if c.error.is_none() {
                std::fs::read_to_string(&c.path)
                    .ok()
                    .and_then(|t| t.parse::<toml::Table>().ok())
                    .map(|t| service_endpoint(&t))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            Row {
                name: c.name,
                folder: Folder::Service(family),
                kind: c.kind,
                endpoint,
                environments: c.environments,
                problem: c.error,
            }
        }));
    }
    out
}

fn db_rows(root: &Path) -> Vec<Row> {
    let dir = root.join(rigel_db::config::DATABASES_DIR);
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
        .map(|name| match rigel_db::load_connection(root, &name) {
            Ok(c) => Row {
                endpoint: db_endpoint(&c),
                kind: c.kind,
                environments: c.environments,
                name,
                folder: Folder::Databases,
                problem: None,
            },
            Err(e) => Row {
                name,
                folder: Folder::Databases,
                kind: String::new(),
                endpoint: String::new(),
                environments: Vec::new(),
                problem: Some(e.to_string()),
            },
        })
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

/// The environment a test uses: the active one when the connection exists there, else the
/// first it is tagged for; untagged connections with no active environment use none.
pub fn test_env(tags: &[String], active: Option<&str>) -> Option<String> {
    active
        .filter(|a| tags.is_empty() || tags.iter().any(|t| t == a))
        .map(str::to_owned)
        .or_else(|| tags.first().cloned())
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
