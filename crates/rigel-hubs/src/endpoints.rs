//! The hosts a connection reaches, and the policy check before it is opened.
//!
//! One function serves both sides of the check: the hubs ask the run's guard about each
//! address before they connect (`check_op("connect", "tcp://host:port/")`), and the MCP
//! server uses the same addresses for the hosts a project used at session start.

use rigel_engine::single::SendGuard;

/// Default port of a connection kind, when its file names only a host.
pub fn default_port(kind: &str) -> Option<u16> {
    Some(match kind {
        "postgres" | "postgresql" => 5432,
        "mysql" | "mariadb" => 3306,
        "mssql" | "sqlserver" => 1433,
        "mongodb" | "mongo" => 27017,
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

/// `host:port` pairs a (resolved) connection table points at: `url`, `brokers`, `servers`,
/// `endpoint`, `address`, or `host` + `port`, plus an `[ssh]` tunnel host. Empty for cloud
/// services that use their default endpoint (SQS, SNS, Pub/Sub, Service Bus, S3 without
/// `endpoint`) and for file databases (SQLite).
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
    fn port_of(v: Option<&toml::Value>) -> Option<u16> {
        v.and_then(|p| {
            p.as_integer()
                .or_else(|| p.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .and_then(|p| u16::try_from(p).ok())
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
        && let Some(p) = port_of(t.get("port")).or_else(|| default_port(kind))
    {
        add(kind, &format!("{}:{p}", bracket(h)), &mut out);
    }
    if let Some(ssh) = t.get("ssh").and_then(toml::Value::as_table)
        && let Some(h) = ssh.get("host").and_then(toml::Value::as_str)
    {
        let p = port_of(ssh.get("port")).unwrap_or(22);
        add(kind, &format!("{}:{p}", bracket(h)), &mut out);
    }
    out
}

/// `host`, in brackets when it is an IPv6 address.
fn bracket(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

/// The URL a guard is asked about for a connection to `host:port`.
pub fn connect_url(host: &str, port: u16) -> String {
    format!("tcp://{}:{port}/", bracket(host))
}

/// Ask `guard` about every address before connection `name` opens (RIGEL-AUDIT-018/072).
pub fn check_connect(
    guard: Option<&dyn SendGuard>,
    name: &str,
    addrs: &[(String, u16)],
) -> Result<(), String> {
    let Some(g) = guard else { return Ok(()) };
    for (h, p) in addrs {
        g.check_op("connect", &connect_url(h, *p))
            .map_err(|e| format!("connection `{name}` to {h}:{p} refused by policy: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(s: &str) -> toml::Table {
        s.parse().unwrap()
    }

    #[test]
    fn database_host_port_and_tunnel() {
        let t = table("host = \"db.internal\"\n[ssh]\nhost = \"bastion\"\nport = 2222");
        assert_eq!(
            addresses("postgres", &t),
            vec![("db.internal".into(), 5432), ("bastion".into(), 2222)]
        );
        let t = table("url = \"postgres://u:p@[::1]:6000/x\"");
        assert_eq!(addresses("postgres", &t), vec![("::1".into(), 6000)]);
        assert_eq!(connect_url("::1", 6000), "tcp://[::1]:6000/");
    }

    #[test]
    fn brokers_and_unresolved_values() {
        let t = table("brokers = \"a:9092, b\"");
        assert_eq!(
            addresses("kafka", &t),
            vec![("a".into(), 9092), ("b".into(), 9092)]
        );
        assert!(addresses("kafka", &table("brokers = \"{{b}}\"")).is_empty());
        assert!(addresses("sqlite", &table("database = \"x.db\"")).is_empty());
    }
}
