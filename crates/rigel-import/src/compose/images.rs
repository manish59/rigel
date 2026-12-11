//! Knowing a service by its image: which product it is, the published port, and the login
//! and database the compose file gives it. Only known images are read; nothing is guessed.

use std::collections::BTreeMap;

use serde_json::Value;

use super::yaml::scalar_text;
use super::{Found, KafkaInfo, PortMap, Product, Redacted};

/// The image name without registry, tag and digest, lower case: `docker.io/library/Postgres:16`
/// is `postgres`, `quay.io/minio/minio@sha256:..` is `minio/minio`.
pub fn image_name(image: &str) -> String {
    let lower = image.trim().to_ascii_lowercase();
    let no_digest = lower.split('@').next().unwrap_or("");
    let mut parts: Vec<&str> = no_digest.split('/').collect();
    if parts.len() > 1 {
        let first = parts[0];
        if first.contains('.')
            || first.contains(':')
            || first == "localhost"
            || first.starts_with("{{")
        {
            parts.remove(0);
        }
    }
    let mut name = parts.join("/");
    // The tag is after the last `:` of the last segment.
    if let Some(slash) = name.rfind('/') {
        if let Some(colon) = name[slash..].find(':') {
            name.truncate(slash + colon);
        }
    } else if let Some(colon) = name.find(':') {
        name.truncate(colon);
    }
    name.strip_prefix("library/").unwrap_or(&name).to_owned()
}

/// The product of `image`, if Rigel knows it.
pub fn product_of(image: &str) -> Option<Product> {
    let n = image_name(image);
    let p = match n.as_str() {
        "postgres"
        | "bitnami/postgresql"
        | "postgis/postgis"
        | "pgvector/pgvector"
        | "timescale/timescaledb" => Product::Postgres,
        "mysql" | "mysql/mysql-server" | "bitnami/mysql" => Product::Mysql,
        "mariadb" | "bitnami/mariadb" => Product::Mariadb,
        "mssql/server" | "mssql/rhel/server" | "azure-sql-edge" => Product::Mssql,
        "mongo" | "bitnami/mongodb" | "mongodb/mongodb-community-server" => Product::Mongodb,
        "redis"
        | "redis/redis-stack"
        | "redis/redis-stack-server"
        | "bitnami/redis"
        | "valkey/valkey"
        | "bitnami/valkey" => Product::Redis,
        "amazon/dynamodb-local" => Product::Dynamodb,
        "bitnami/kafka" | "confluentinc/cp-kafka" | "apache/kafka" | "apache/kafka-native" => {
            Product::Kafka
        }
        "rabbitmq" | "bitnami/rabbitmq" => Product::Rabbitmq,
        "nats" | "bitnami/nats" => Product::Nats,
        "eclipse-mosquitto" => Product::Mosquitto,
        "minio/minio" | "bitnami/minio" | "minio" => Product::Minio,
        "axllent/mailpit" | "mailhog/mailhog" | "rnwood/smtp4dev" | "mailpit" | "mailhog" => {
            Product::Smtp
        }
        _ => return None,
    };
    Some(p)
}

/// Split a `command` the way a shell would for simple cases (quotes, no expansion).
pub fn command_tokens(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().filter_map(scalar_text).collect(),
        Value::String(s) => split_words(s),
        _ => Vec::new(),
    }
}

fn split_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if started || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The value after `flag` (`--pass x` or `--pass=x`) in command words.
fn flag_value(tokens: &[String], flag: &str) -> Option<String> {
    let eq = format!("{flag}=");
    tokens.iter().enumerate().find_map(|(i, t)| {
        if t == flag {
            tokens.get(i + 1).cloned()
        } else {
            t.strip_prefix(&eq).map(str::to_owned)
        }
    })
}

/// The published TCP ports of a service (`ports:` short and long syntax). Ranges, UDP and
/// ports with an unset variable are left out; the reason goes to `notes`.
pub fn read_ports(v: Option<&Value>, notes: &mut Vec<String>) -> Vec<PortMap> {
    let Some(Value::Array(items)) = v else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        match item {
            Value::Object(m) => {
                let proto = m.get("protocol").and_then(scalar_text);
                if proto.is_some_and(|p| !p.eq_ignore_ascii_case("tcp")) {
                    continue;
                }
                let target = m
                    .get("target")
                    .and_then(scalar_text)
                    .and_then(|t| t.parse().ok());
                let Some(container) = target else {
                    continue;
                };
                let host = m.get("published").and_then(scalar_text);
                out.push(PortMap {
                    host: host_port(host.as_deref(), notes),
                    container,
                });
            }
            other => {
                let Some(text) = scalar_text(other) else {
                    continue;
                };
                if let Some(p) = short_port(&text, notes) {
                    out.push(p);
                }
            }
        }
    }
    out
}

fn host_port(text: Option<&str>, notes: &mut Vec<String>) -> Option<u16> {
    let t = text?.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(p) = t.parse() {
        return Some(p);
    }
    if t.contains("{{") {
        notes.push(format!(
            "A published port is `{t}`: add the variable to .env to use it."
        ));
    } else if t.contains('-') {
        notes.push("A port range is not read.".to_owned());
    }
    None
}

/// `5432`, `5432:5432`, `127.0.0.1:5432:5432`, `[::1]:5432:5432`, any with `/tcp`.
fn short_port(text: &str, notes: &mut Vec<String>) -> Option<PortMap> {
    let (body, proto) = text.split_once('/').unwrap_or((text, "tcp"));
    if !proto.eq_ignore_ascii_case("tcp") {
        return None;
    }
    // Drop a leading host address (an IPv6 one is in brackets).
    let rest = if let Some(r) = body.strip_prefix('[') {
        r.split_once("]:").map(|(_, r)| r)?
    } else {
        body
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (host, container) = match (body.starts_with('['), parts.as_slice()) {
        (_, [c]) => (None, *c),
        (_, [h, c]) | (false, [_, h, c]) => (Some(*h), *c),
        _ => return None,
    };
    let container: u16 = match container.parse() {
        Ok(c) => c,
        Err(_) => {
            if container.contains('-') {
                notes.push("A port range is not read.".to_owned());
            }
            return None;
        }
    };
    Some(PortMap {
        host: host_port(host, notes),
        container,
    })
}

fn first(env: &BTreeMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| env.get(*k).filter(|v| !v.is_empty()).cloned())
}

fn has_file_form(env: &BTreeMap<String, String>, keys: &[&str]) -> bool {
    keys.iter().any(|k| env.contains_key(*k))
}

/// The listeners a Kafka broker advertises: `(name, host, port)`.
fn advertised(env: &BTreeMap<String, String>) -> Vec<Listener> {
    let Some(text) = first(
        env,
        &[
            "KAFKA_ADVERTISED_LISTENERS",
            "KAFKA_CFG_ADVERTISED_LISTENERS",
        ],
    ) else {
        return Vec::new();
    };
    text.split(',')
        .filter_map(|l| {
            let (name, addr) = l.trim().split_once("://")?;
            let (host, port) = addr.rsplit_once(':')?;
            Some((name.to_owned(), host.to_owned(), port.parse().ok()?))
        })
        .collect()
}

/// Whether `host` always means this computer.
pub fn is_local_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "[::1]" | "0.0.0.0"
    )
}

/// Read one known service.
pub fn analyse(
    product: Product,
    env: &BTreeMap<String, String>,
    command: &[String],
    ports: &[PortMap],
    notes: Vec<String>,
) -> Found {
    let mut f = Found {
        product,
        container_port: product.ports()[0],
        published: None,
        user: None,
        password: None,
        token: None,
        database: None,
        vhost: None,
        region: None,
        kafka: None,
        default_login: false,
        notes,
    };
    let redact = |s: Option<String>| s.map(Redacted::new);
    match product {
        Product::Postgres => {
            let user = first(env, &["POSTGRES_USER", "POSTGRESQL_USERNAME"])
                .unwrap_or_else(|| "postgres".to_owned());
            f.database =
                first(env, &["POSTGRES_DB", "POSTGRESQL_DATABASE"]).or_else(|| Some(user.clone()));
            f.user = Some(user);
            f.password = redact(first(env, &["POSTGRES_PASSWORD", "POSTGRESQL_PASSWORD"]));
            if f.password.is_none() {
                f.notes.push(no_password(
                    has_file_form(env, &["POSTGRES_PASSWORD_FILE"]),
                    env.get("POSTGRES_HOST_AUTH_METHOD")
                        .is_some_and(|m| m == "trust"),
                ));
            }
        }
        Product::Mysql | Product::Mariadb => {
            let maria = product == Product::Mariadb;
            let pick = |a: &str, b: &str| {
                if maria {
                    first(env, &[a, b])
                } else {
                    first(env, &[b, a])
                }
            };
            let app_user = pick("MARIADB_USER", "MYSQL_USER");
            f.database = pick("MARIADB_DATABASE", "MYSQL_DATABASE");
            match app_user {
                Some(u) => {
                    f.user = Some(u);
                    f.password = redact(pick("MARIADB_PASSWORD", "MYSQL_PASSWORD"));
                }
                None => {
                    f.user = Some("root".to_owned());
                    f.password = redact(pick("MARIADB_ROOT_PASSWORD", "MYSQL_ROOT_PASSWORD"));
                }
            }
            if f.password.is_none() {
                let empty_ok = first(
                    env,
                    &[
                        "MYSQL_ALLOW_EMPTY_PASSWORD",
                        "MARIADB_ALLOW_EMPTY_ROOT_PASSWORD",
                    ],
                )
                .is_some();
                f.notes.push(no_password(
                    has_file_form(env, &["MYSQL_ROOT_PASSWORD_FILE", "MYSQL_PASSWORD_FILE"]),
                    empty_ok,
                ));
            }
        }
        Product::Mssql => {
            f.user = Some("sa".to_owned());
            f.password = redact(first(env, &["MSSQL_SA_PASSWORD", "SA_PASSWORD"]));
            if f.password.is_none() {
                f.notes.push(no_password(false, false));
            }
        }
        Product::Mongodb => {
            f.user = first(
                env,
                &[
                    "MONGO_INITDB_ROOT_USERNAME",
                    "MONGODB_ROOT_USER",
                    "MONGODB_USERNAME",
                ],
            );
            f.password = redact(first(
                env,
                &[
                    "MONGO_INITDB_ROOT_PASSWORD",
                    "MONGODB_ROOT_PASSWORD",
                    "MONGODB_PASSWORD",
                ],
            ));
            f.database = first(env, &["MONGO_INITDB_DATABASE", "MONGODB_DATABASE"]);
        }
        Product::Redis => {
            let args: Vec<String> = first(env, &["REDIS_ARGS"])
                .map(|a| split_words(&a))
                .unwrap_or_default();
            f.password = redact(
                flag_value(command, "--requirepass")
                    .or_else(|| flag_value(&args, "--requirepass"))
                    .or_else(|| first(env, &["REDIS_PASSWORD"])),
            );
        }
        Product::Dynamodb => {
            f.region = Some("us-east-1".to_owned());
            f.notes.push(
                "DynamoDB Local accepts any region and key; Rigel uses us-east-1 and a dummy key."
                    .to_owned(),
            );
        }
        Product::Kafka => {
            let listeners = advertised(env);
            let chosen = choose_kafka(&listeners, ports);
            if let Some((m, l)) = chosen {
                f.container_port = m.container;
                f.published = m.host;
                if let Some((_, host, port)) = l {
                    f.kafka = Some(KafkaInfo {
                        advertised_host: host.clone(),
                        advertised_port: *port,
                        resolves: None,
                    });
                }
                return finish_ports(f, ports, true);
            }
        }
        Product::Rabbitmq => {
            f.user = Some(
                first(env, &["RABBITMQ_DEFAULT_USER", "RABBITMQ_USERNAME"])
                    .unwrap_or_else(|| "guest".to_owned()),
            );
            f.password = redact(first(env, &["RABBITMQ_DEFAULT_PASS", "RABBITMQ_PASSWORD"]));
            if f.password.is_none() {
                f.password = Some(Redacted::new("guest".to_owned()));
                f.default_login = true;
                f.notes
                    .push("No password in the file: using RabbitMQ's default login, guest.".into());
            }
            f.vhost = first(env, &["RABBITMQ_DEFAULT_VHOST", "RABBITMQ_VHOST"]);
        }
        Product::Nats => {
            f.user = flag_value(command, "--user");
            f.password = redact(flag_value(command, "--pass"));
            f.token = redact(flag_value(command, "--auth"));
        }
        Product::Mosquitto => {}
        Product::Minio => {
            f.user = Some(
                first(env, &["MINIO_ROOT_USER", "MINIO_ACCESS_KEY"])
                    .unwrap_or_else(|| "minioadmin".to_owned()),
            );
            f.password = redact(first(env, &["MINIO_ROOT_PASSWORD", "MINIO_SECRET_KEY"]));
            if f.password.is_none() {
                f.password = Some(Redacted::new("minioadmin".to_owned()));
                f.default_login = true;
                f.notes.push(
                    "No password in the file: using MinIO's default login, minioadmin.".into(),
                );
            }
            f.region = Some(
                first(env, &["MINIO_REGION", "MINIO_REGION_NAME"])
                    .unwrap_or_else(|| "us-east-1".to_owned()),
            );
        }
        Product::Smtp => {}
    }
    finish_ports(f, ports, false)
}

fn no_password(from_file: bool, allowed: bool) -> String {
    if from_file {
        "The password is read from a file: set it yourself after importing.".to_owned()
    } else if allowed {
        "The server needs no password.".to_owned()
    } else {
        "No password found in the file.".to_owned()
    }
}

/// Pick the mapping for the product's own port (unless Kafka already chose one).
fn finish_ports(mut f: Found, ports: &[PortMap], chosen: bool) -> Found {
    if chosen {
        return f;
    }
    let wanted = f.product.ports();
    let hit = wanted
        .iter()
        .find_map(|w| ports.iter().find(|p| p.container == *w));
    if let Some(m) = hit {
        f.container_port = m.container;
        f.published = m.host;
    }
    f
}

/// An advertised listener: name, host, port.
type Listener = (String, String, u16);

type KafkaPick<'a> = (PortMap, Option<&'a Listener>);

/// The published mapping clients on this machine use, and the listener behind it. The
/// advertised port normally equals the published host port; failing that, the container one.
fn choose_kafka<'a>(listeners: &'a [Listener], ports: &[PortMap]) -> Option<KafkaPick<'a>> {
    let published: Vec<&PortMap> = ports.iter().filter(|p| p.host.is_some()).collect();
    // Prefer a listener on this computer, then one named like an outside one.
    let rank = |l: &Listener| {
        let n = l.0.to_ascii_uppercase();
        if is_local_host(&l.1) {
            0
        } else if ["EXTERNAL", "HOST", "OUTSIDE", "LOCAL", "PUBLIC"]
            .iter()
            .any(|w| n.contains(w))
        {
            1
        } else {
            2
        }
    };
    let pick = |matches: &dyn Fn(&PortMap, &Listener) -> bool| {
        published
            .iter()
            .flat_map(|m| listeners.iter().map(move |l| (*m, l)))
            .filter(|(m, l)| matches(m, l))
            .min_by_key(|(_, l)| rank(l))
            .map(|(m, l)| (m.clone(), Some(l)))
    };
    if let Some(p) = pick(&|m, l| Some(l.2) == m.host) {
        return Some(p);
    }
    if let Some(p) = pick(&|m, l| l.2 == m.container) {
        return Some(p);
    }
    let wanted = Product::Kafka.ports();
    wanted
        .iter()
        .find_map(|w| published.iter().find(|p| p.container == *w))
        .map(|m| ((*m).clone(), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_names_drop_registry_tag_and_digest() {
        assert_eq!(image_name("postgres:16"), "postgres");
        assert_eq!(
            image_name("docker.io/library/Postgres:16-alpine"),
            "postgres"
        );
        assert_eq!(
            image_name("quay.io/minio/minio:RELEASE.2024"),
            "minio/minio"
        );
        assert_eq!(
            image_name("mcr.microsoft.com/mssql/server:2022-latest"),
            "mssql/server"
        );
        assert_eq!(image_name("localhost:5000/team/app:1"), "team/app");
        assert_eq!(image_name("redis@sha256:abc"), "redis");
        assert_eq!(image_name("{{REG}}/bitnami/kafka:{{TAG}}"), "bitnami/kafka");
        assert_eq!(
            product_of("confluentinc/cp-kafka:7.6.0"),
            Some(Product::Kafka)
        );
        assert_eq!(product_of("myorg/postgres-custom"), None);
        assert_eq!(product_of("mycorp/app"), None);
    }

    #[test]
    fn short_and_long_ports() {
        let mut notes = Vec::new();
        let v = serde_json::json!([
            "5432", "6000:5432", "127.0.0.1:6001:5433", "[::1]:6002:5434/tcp",
            "5353:53/udp", "7000-7010:7000-7010", "{{P}}:80", 8080,
            {"target": 3306, "published": "3307", "protocol": "tcp"},
            {"target": 1433, "published": 1434, "host_ip": "127.0.0.1"},
        ]);
        let ports = read_ports(Some(&v), &mut notes);
        let pairs: Vec<(Option<u16>, u16)> = ports.iter().map(|p| (p.host, p.container)).collect();
        assert_eq!(
            pairs,
            vec![
                (None, 5432),
                (Some(6000), 5432),
                (Some(6001), 5433),
                (Some(6002), 5434),
                (None, 80),
                (None, 8080),
                (Some(3307), 3306),
                (Some(1434), 1433),
            ]
        );
        assert!(notes.iter().any(|n| n.contains("range")));
        assert!(notes.iter().any(|n| n.contains("{{P}}")));
    }

    #[test]
    fn command_words_keep_quoted_values() {
        let v = serde_json::json!("redis-server --requirepass 'a b' --appendonly yes");
        assert_eq!(
            command_tokens(&v),
            vec![
                "redis-server",
                "--requirepass",
                "a b",
                "--appendonly",
                "yes"
            ]
        );
        assert_eq!(
            flag_value(
                &command_tokens(&serde_json::json!(["x", "--pass=s3"])),
                "--pass"
            ),
            Some("s3".to_owned())
        );
    }
}
