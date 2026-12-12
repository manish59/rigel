//! `create_connection` and `test_connection`: connection files an agent writes follow the
//! same rules as the desktop form and `rigel validate` (no credentials in the file, one set
//! of values per connection, known kinds only), and the agent may not make a connection
//! writable: `allow_writes` is a person's decision.

use std::path::{Path, PathBuf};

use rigel_model::connection::{self as conn, Family};
use rigel_model::project::CONNECTIONS_DIR;
use serde_json::{Value, json};

/// Kinds a `databases/` connection can have (`rigel-db` and `rigel-db-nosql` drivers).
pub const DB_KINDS: &[&str] = &[
    "postgres", "mysql", "mariadb", "sqlite", "mssql", "mongodb", "redis", "dynamodb",
];

/// Where a connection lives: `databases/` (rigel-db) or one of the other families.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Database,
    Other(Family),
}

impl Place {
    /// Folder name under `connections/`.
    pub fn dir(self) -> &'static str {
        match self {
            Place::Database => "databases",
            Place::Other(f) => f.dir(),
        }
    }

    fn all() -> [Place; 4] {
        [
            Place::Database,
            Place::Other(Family::Messaging),
            Place::Other(Family::Storage),
            Place::Other(Family::Observability),
        ]
    }
}

fn known_kinds() -> String {
    let mut k: Vec<&str> = DB_KINDS.to_vec();
    for f in Family::ALL {
        k.extend(
            f.kinds()
                .iter()
                .filter(|x| !k.contains(x))
                .collect::<Vec<_>>(),
        );
    }
    k.join(", ")
}

/// The folder for `kind`, or for `family` when given. `redis` is both a database (`pm.db`,
/// db items) and a messaging kind (message waits), so it needs `family`.
pub fn place_for(kind: &str, family: Option<&str>) -> Result<Place, String> {
    let in_db = DB_KINDS.contains(&kind);
    let other = Family::of_kind(kind);
    match family.map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) => {
            let p = Place::all()
                .into_iter()
                .find(|p| p.dir() == f)
                .ok_or_else(|| {
                    format!("unknown family `{f}` (databases, messaging, storage, observability)")
                })?;
            let fits = match p {
                Place::Database => in_db,
                Place::Other(fam) => fam.kinds().contains(&kind),
            };
            if fits {
                Ok(p)
            } else {
                Err(format!(
                    "`{kind}` is not a {f} kind (known kinds: {})",
                    known_kinds()
                ))
            }
        }
        None => match (in_db, other) {
            (true, Some(f)) => Err(format!(
                "`{kind}` can be a database connection (pm.db, db items) or a {0} connection \
                 (message waits): set `family` to \"databases\" or \"{0}\"",
                f.dir()
            )),
            (true, None) => Ok(Place::Database),
            (false, Some(f)) => Ok(Place::Other(f)),
            (false, None) => Err(format!(
                "unknown connection kind `{kind}` (known kinds: {})",
                known_kinds()
            )),
        },
    }
}

/// What `create_connection` was asked to write.
#[derive(Debug, Clone, Default)]
pub struct NewConnection {
    pub name: String,
    pub kind: String,
    pub family: Option<String>,
    pub settings: Option<Value>,
    pub environments: Vec<String>,
    pub replace: bool,
}

/// A connection name that is also a plain file name: letters, digits, `-` and `_`.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !name.starts_with('-')
}

/// Every `*_var` value in `t` (nested tables too): the secret names the user must set.
fn secret_names(t: &toml::Table, out: &mut Vec<String>) {
    for (k, v) in t {
        match v {
            toml::Value::Table(sub) => secret_names(sub, out),
            toml::Value::String(s)
                if k.ends_with("_var") && !s.trim().is_empty() && !out.contains(s) =>
            {
                out.push(s.clone());
            }
            _ => {}
        }
    }
}

/// Validate and write `connections/<family>/<name>.toml`. Returns the written path
/// (relative to the project) and the secret names the user must set.
pub fn create(project: &Path, a: &NewConnection) -> Result<Value, String> {
    let name = a.name.trim();
    if !plain_name(name) {
        return Err(format!(
            "invalid connection name `{name}`: use letters, digits, `-` and `_` (items name it \
             as `connection = \"{name}\"`)"
        ));
    }
    let kind = a.kind.trim();
    let place = place_for(kind, a.family.as_deref())?;
    let mut t = match &a.settings {
        None | Some(Value::Null) => toml::Table::new(),
        Some(v @ Value::Object(_)) => toml::Table::try_from(v)
            .map_err(|e| format!("settings cannot be written as TOML: {e}"))?,
        Some(_) => {
            return Err(
                "settings must be a JSON object of the file's keys, e.g. {\"host\": \"{{db_host}}\", \
                 \"port\": 5432, \"database\": \"orders\", \"user_var\": \"ORDERS_DB_USER\", \
                 \"password_var\": \"ORDERS_DB_PASSWORD\"}"
                    .into(),
            );
        }
    };
    match t.get("kind").and_then(toml::Value::as_str) {
        Some(k) if k != kind => {
            return Err(format!("settings.kind is `{k}` but kind is `{kind}`"));
        }
        _ => {}
    }
    t.insert("kind".into(), toml::Value::String(kind.into()));
    if t.contains_key("env") {
        return Err(
            "`[env.<name>]` sections are not used any more: one set of values per connection, \
             with {{variables}} for what differs per environment"
                .into(),
        );
    }
    if t.contains_key("environments") && !a.environments.is_empty() {
        return Err("give environments once: in `environments` or in settings, not both".into());
    }
    if !a.environments.is_empty() {
        conn::set_environments(&mut t, &a.environments);
    }
    if t.get("allow_writes").and_then(toml::Value::as_bool) == Some(true) {
        return Err(
            "an agent may not make a connection writable: connections are read-only by default, \
             and a person sets `allow_writes = true` in the file themselves (production stays \
             read-only either way)"
                .into(),
        );
    }
    // Literal passwords, tokens, keys and passwords inside URLs are refused.
    conn::check_save(&t)?;
    let missing = conn::missing_required(kind, &t);
    if !missing.is_empty() {
        return Err(format!(
            "a `{kind}` connection needs {} (as values or {{{{variables}}}})",
            missing.join(", ")
        ));
    }

    let root = project.join(CONNECTIONS_DIR);
    if !a.replace {
        for p in Place::all() {
            let other = root.join(p.dir()).join(format!("{name}.toml"));
            if other.exists() {
                return Err(format!(
                    "a connection named `{name}` already exists ({}/{}/{name}.toml); pick another \
                     name, or pass replace: true to overwrite it",
                    CONNECTIONS_DIR,
                    p.dir()
                ));
            }
        }
    }
    match place {
        Place::Database => {
            let text = toml::to_string(&t).map_err(|e| e.to_string())?;
            let cfg = rigel_db::config::ConnectionConfig::from_toml(&text)
                .map_err(|e| format!("not a valid database connection: {e}"))?;
            rigel_db::config::save_connection(&root, name, &cfg).map_err(|e| e.to_string())?;
        }
        Place::Other(f) => {
            conn::save(&root, f, name, &t, !a.replace)?;
        }
    }
    let mut secrets = Vec::new();
    secret_names(&t, &mut secrets);
    let rel = format!("{CONNECTIONS_DIR}/{}/{name}.toml", place.dir());
    let mut out = json!({
        "written": true,
        "path": rel,
        "family": place.dir(),
        "kind": kind,
        "read_only": true,
        "use_it_as": format!("connection = \"{name}\""),
    });
    if !secrets.is_empty() {
        out["secrets_to_set"] = json!(secrets);
        out["note"] = json!(
            "The user stores each secret themselves: the Rigel app's environment editor (OS \
             keychain) or RIGEL_SECRET_<NAME> in CI. Never ask for or write the values."
        );
    }
    Ok(out)
}

/// The connection file named `name` (searching every family, or only `family`).
pub fn find(
    project: &Path,
    name: &str,
    family: Option<&str>,
) -> Result<(Place, PathBuf, toml::Table), String> {
    let root = project.join(CONNECTIONS_DIR);
    let wanted = family.map(str::trim).filter(|f| !f.is_empty());
    let mut found: Vec<(Place, PathBuf)> = Place::all()
        .into_iter()
        .filter(|p| wanted.is_none_or(|w| p.dir() == w))
        .map(|p| (p, root.join(p.dir()).join(format!("{name}.toml"))))
        .filter(|(_, path)| path.is_file())
        .collect();
    if !plain_name(name) || found.is_empty() {
        return Err(format!(
            "no connection named `{name}` (project_overview lists them; create_connection adds one)"
        ));
    }
    if found.len() > 1 {
        let dirs: Vec<&str> = found.iter().map(|(p, _)| p.dir()).collect();
        return Err(format!(
            "`{name}` exists in {}: set `family` to say which",
            dirs.join(" and ")
        ));
    }
    let (place, path) = found.remove(0);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let t: toml::Table = text.parse().map_err(|_| {
        format!(
            "{CONNECTIONS_DIR}/{}/{name}.toml is not valid TOML",
            place.dir()
        )
    })?;
    Ok((place, path, t))
}

/// Default port of a broker or backend when the address has none.
fn default_port(kind: &str) -> Option<u16> {
    Some(match kind {
        "kafka" => 9092,
        "amqp" => 5672,
        "mqtt" => 1883,
        "nats" => 4222,
        "redis" => 6379,
        "smtp" => 25,
        "loki" => 3100,
        "elasticsearch" | "opensearch" => 9200,
        "jaeger" => 16686,
        "tempo" => 3200,
        _ => return None,
    })
}

/// `host:port` pairs a (resolved) non-database connection points at: `url`, `brokers`,
/// `servers`, `endpoint`, `address`, or `host` + `port`. Empty for cloud services that use
/// their default endpoint (SQS, SNS, Pub/Sub, Service Bus, S3 without `endpoint`).
pub fn addresses(kind: &str, t: &toml::Table) -> Vec<(String, u16)> {
    fn add(kind: &str, raw: &str, out: &mut Vec<(String, u16)>) {
        let raw = raw.trim();
        if raw.is_empty() || raw.contains("{{") {
            return;
        }
        let with_scheme = if raw.contains("://") {
            raw.to_owned()
        } else {
            format!("tcp://{raw}")
        };
        if let Ok(u) = url::Url::parse(&with_scheme)
            && let Some(h) = u.host_str()
        {
            let port = u
                .port_or_known_default()
                .or_else(|| default_port(kind))
                .unwrap_or(0);
            let h = h.trim_start_matches('[').trim_end_matches(']').to_owned();
            if port != 0 && !out.iter().any(|(a, p)| *a == h && *p == port) {
                out.push((h, port));
            }
        }
    }
    let mut out: Vec<(String, u16)> = Vec::new();
    for key in ["url", "brokers", "servers", "endpoint", "address"] {
        match t.get(key) {
            Some(toml::Value::String(s)) => s.split(',').for_each(|x| add(kind, x, &mut out)),
            Some(toml::Value::Array(a)) => a
                .iter()
                .filter_map(toml::Value::as_str)
                .for_each(|x| add(kind, x, &mut out)),
            _ => {}
        }
    }
    if out.is_empty()
        && let Some(h) = t.get("host").and_then(toml::Value::as_str)
    {
        let port = t
            .get("port")
            .and_then(|p| {
                p.as_integer()
                    .or_else(|| p.as_str().and_then(|s| s.parse().ok()))
            })
            .and_then(|p| u16::try_from(p).ok())
            .or_else(|| default_port(kind));
        if let Some(p) = port {
            add(kind, &format!("{h}:{p}"), &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nc(name: &str, kind: &str, settings: Value) -> NewConnection {
        NewConnection {
            name: name.into(),
            kind: kind.into(),
            settings: Some(settings),
            ..Default::default()
        }
    }

    #[test]
    fn writes_a_database_connection_without_credentials() {
        let d = tempfile::tempdir().unwrap();
        let out = create(
            d.path(),
            &nc(
                "orders-db",
                "postgres",
                json!({"host": "{{orders_db_host}}", "port": 5432, "database": "orders",
                       "user_var": "ORDERS_DB_USER", "password_var": "ORDERS_DB_PASSWORD"}),
            ),
        )
        .unwrap();
        assert_eq!(out["path"], "connections/databases/orders-db.toml");
        assert_eq!(
            out["secrets_to_set"],
            json!(["ORDERS_DB_PASSWORD", "ORDERS_DB_USER"])
        );
        let text =
            std::fs::read_to_string(d.path().join("connections/databases/orders-db.toml")).unwrap();
        assert!(text.contains("kind = \"postgres\""), "{text}");
        assert!(!text.contains("allow_writes"), "{text}");
        // It loads the way runs load it.
        let cfg = rigel_db::config::load_connection(&d.path().join("connections"), "orders-db");
        assert!(cfg.is_ok(), "{cfg:?}");
    }

    #[test]
    fn refuses_literal_secrets_writable_connections_and_bad_names() {
        let d = tempfile::tempdir().unwrap();
        let e = create(
            d.path(),
            &nc(
                "db",
                "postgres",
                json!({"host": "h", "database": "x", "password": "hunter2"}),
            ),
        )
        .unwrap_err();
        assert!(e.contains("password_var"), "{e}");
        assert!(!e.contains("hunter2"), "{e}");
        let e = create(
            d.path(),
            &nc(
                "q",
                "amqp",
                json!({"url": "amqp://app:hunter2@rabbit:5672"}),
            ),
        )
        .unwrap_err();
        assert!(e.contains("password in the URL"), "{e}");
        let e = create(
            d.path(),
            &nc(
                "db",
                "sqlite",
                json!({"database": "./a.db", "allow_writes": true}),
            ),
        )
        .unwrap_err();
        assert!(e.contains("may not make a connection writable"), "{e}");
        for bad in ["../x", "a/b", ".hidden", "", "with space"] {
            assert!(create(d.path(), &nc(bad, "sqlite", json!({"database": "a.db"}))).is_err());
        }
        assert!(
            !d.path().join("connections").exists()
                || std::fs::read_dir(d.path().join("connections"))
                    .unwrap()
                    .count()
                    == 0
        );
    }

    #[test]
    fn kind_decides_the_folder_and_redis_needs_a_family() {
        assert_eq!(
            place_for("kafka", None),
            Ok(Place::Other(Family::Messaging))
        );
        assert_eq!(place_for("s3", None), Ok(Place::Other(Family::Storage)));
        assert_eq!(place_for("mssql", None), Ok(Place::Database));
        assert!(place_for("redis", None).unwrap_err().contains("family"));
        assert_eq!(
            place_for("redis", Some("messaging")),
            Ok(Place::Other(Family::Messaging))
        );
        assert_eq!(place_for("redis", Some("databases")), Ok(Place::Database));
        assert!(place_for("kafka", Some("databases")).is_err());
        assert!(
            place_for("oracle", None)
                .unwrap_err()
                .contains("known kinds")
        );
    }

    #[test]
    fn an_existing_name_is_refused_unless_replaced() {
        let d = tempfile::tempdir().unwrap();
        let a = nc("events", "kafka", json!({"brokers": "localhost:9092"}));
        create(d.path(), &a).unwrap();
        let e = create(d.path(), &a).unwrap_err();
        assert!(e.contains("already exists"), "{e}");
        // Not even in another family.
        let e = create(
            d.path(),
            &nc("events", "sqlite", json!({"database": "a.db"})),
        )
        .unwrap_err();
        assert!(e.contains("already exists"), "{e}");
        let mut r = nc("events", "kafka", json!({"brokers": "localhost:19092"}));
        r.replace = true;
        create(d.path(), &r).unwrap();
        let (place, _, t) = find(d.path(), "events", None).unwrap();
        assert_eq!(place, Place::Other(Family::Messaging));
        assert_eq!(t["brokers"].as_str(), Some("localhost:19092"));
    }

    #[test]
    fn missing_required_fields_are_named() {
        let d = tempfile::tempdir().unwrap();
        let e = create(d.path(), &nc("s", "s3", json!({}))).unwrap_err();
        assert!(e.contains("needs"), "{e}");
    }

    #[test]
    fn addresses_come_from_urls_lists_and_host_port() {
        let t: toml::Table = "kind = \"kafka\"\nbrokers = \"k1:9093, k2\"\n"
            .parse()
            .unwrap();
        assert_eq!(
            addresses("kafka", &t),
            vec![("k1".into(), 9093), ("k2".into(), 9092)]
        );
        let t: toml::Table = "kind = \"amqp\"\nurl = \"amqp://app@rabbit:5673/vh\"\n"
            .parse()
            .unwrap();
        assert_eq!(addresses("amqp", &t), vec![("rabbit".into(), 5673)]);
        let t: toml::Table = "kind = \"smtp\"\nhost = \"127.0.0.1\"\nport = 1025\n"
            .parse()
            .unwrap();
        assert_eq!(addresses("smtp", &t), vec![("127.0.0.1".into(), 1025)]);
        let t: toml::Table = "kind = \"minio\"\nendpoint = \"http://127.0.0.1:19000\"\n"
            .parse()
            .unwrap();
        assert_eq!(addresses("minio", &t), vec![("127.0.0.1".into(), 19000)]);
        // Unresolved variables and cloud defaults give nothing to probe.
        let t: toml::Table = "kind = \"kafka\"\nbrokers = \"{{kafka}}\"\n"
            .parse()
            .unwrap();
        assert!(addresses("kafka", &t).is_empty());
        let t: toml::Table = "kind = \"sqs\"\nregion = \"us-east-1\"\n".parse().unwrap();
        assert!(addresses("sqs", &t).is_empty());
    }
}
