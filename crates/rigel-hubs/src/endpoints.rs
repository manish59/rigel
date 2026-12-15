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
/// `endpoint`, `address` or `[options] endpoint`, else `host` + `port`, plus an `[ssh]`
/// tunnel host. A connection string is read the way the drivers read it: every host of a
/// multi-host URL, a PostgreSQL query `host=` / `hostaddr=` / `port=`, and the server of an
/// ADO.NET string. A value that names a host this function cannot read yields a
/// placeholder address, unique to the value, that no host rule allows (RIGEL-AUDIT-077), so
/// an unreadable string fails closed. Empty for cloud services that use their default
/// endpoint (SQS, SNS, Pub/Sub, Service Bus, DynamoDB or S3 without `endpoint`) and for file
/// databases (SQLite).
pub fn addresses(kind: &str, t: &toml::Table) -> Vec<(String, u16)> {
    fn port_of(v: Option<&toml::Value>) -> Option<u16> {
        v.and_then(|p| {
            p.as_integer()
                .or_else(|| p.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .and_then(|p| u16::try_from(p).ok())
    }
    if matches!(kind, "sqlite" | "sqlite3") {
        return Vec::new();
    }
    let mut out: Vec<(String, u16)> = Vec::new();
    let mut values: Vec<&str> = Vec::new();
    let options = t.get("options").and_then(toml::Value::as_table);
    for v in ["url", "brokers", "servers", "endpoint", "address"]
        .iter()
        .filter_map(|k| t.get(*k))
        .chain(options.and_then(|o| o.get("endpoint")))
    {
        match v {
            toml::Value::String(s) => values.push(s),
            toml::Value::Array(a) => values.extend(a.iter().filter_map(toml::Value::as_str)),
            _ => {}
        }
    }
    for v in values {
        add_value(kind, v, &mut out);
    }
    if out.is_empty() {
        let host = t.get("host").and_then(toml::Value::as_str).or(
            // With no host the drivers dial the local machine, under these names.
            match kind {
                // A URL from a secret or the item names the host instead.
                _ if ["url", "url_var", "url_env", "url__inline"]
                    .iter()
                    .any(|k| t.contains_key(*k)) =>
                {
                    None
                }
                "mongodb" | "mongo" | "redis" => Some("127.0.0.1"),
                "postgres" | "postgresql" | "mysql" | "mariadb" | "mssql" | "sqlserver" => {
                    Some("localhost")
                }
                _ => None,
            },
        );
        if let Some(h) = host
            && let Some(p) = port_of(t.get("port")).or_else(|| default_port(kind))
        {
            add_value(kind, &format!("{}:{p}", bracket(h)), &mut out);
        }
    }
    if let Some(ssh) = t.get("ssh").and_then(toml::Value::as_table)
        && let Some(h) = ssh.get("host").and_then(toml::Value::as_str)
    {
        let p = port_of(ssh.get("port")).unwrap_or(22);
        add_value(kind, &format!("{}:{p}", bracket(h)), &mut out);
    }
    out
}

/// Add the addresses one configured value (a URL, `host:port`, comma list item or ADO.NET
/// string) points at; an unreadable value adds its placeholder.
fn add_value(kind: &str, raw: &str, out: &mut Vec<(String, u16)>) {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains("{{") {
        return;
    }
    let found = if !raw.contains("://") && raw.contains('=') {
        ado_server(kind, raw, out)
    } else if raw.contains(',') && (raw.matches("://").count() > 1 || !raw.contains("://")) {
        // A list: `a:9092,b`, or `nats://a,nats://b`.
        let mut any = false;
        for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            any |= url_hosts(kind, part, out);
        }
        any
    } else {
        url_hosts(kind, raw, out)
    };
    if !found && !is_socket_only(raw) {
        push(out, unreadable(raw), default_port(kind).unwrap_or(1));
    }
}

/// Hosts of a URL (or bare `host:port`), every host of a multi-host authority included,
/// plus a PostgreSQL query `host=` / `hostaddr=` / `port=`. False when no host was read.
fn url_hosts(kind: &str, raw: &str, out: &mut Vec<(String, u16)>) -> bool {
    let raw = raw.strip_prefix("jdbc:").unwrap_or(raw);
    let (scheme, rest) = raw.split_once("://").unwrap_or(("tcp", raw));
    let mut ports: Vec<u16> = Vec::new();
    let mut hosts: Vec<(String, Option<u16>)> = Vec::new();
    let query: String;
    if let Ok(u) = url::Url::parse(&format!("{scheme}://{rest}"))
        && let Some(h) = u.host_str()
    {
        // `postgres://u@%2Ftmp/db`: a Unix socket directory, local.
        if h.len() > 2 && h[..3].eq_ignore_ascii_case("%2f") {
            return true;
        }
        hosts.push((
            h.trim_matches(['[', ']']).to_owned(),
            u.port_or_known_default(),
        ));
        query = u.query().unwrap_or_default().to_owned();
    } else {
        // A multi-host authority (`mongodb://a:1,b:2/db`, `postgres://a,b/db`), which the
        // URL parser refuses.
        let end = rest.rfind('@').map_or(0, |i| i + 1);
        let tail_at = rest[end..]
            .find(['/', '?', '#'])
            .map_or(rest.len(), |i| end + i);
        let (authority, tail) = (&rest[end..tail_at], &rest[tail_at..]);
        for part in authority.split(',').filter(|p| !p.is_empty()) {
            if let Ok(u) = url::Url::parse(&format!("{scheme}://{part}/"))
                && let Some(h) = u.host_str()
            {
                hosts.push((
                    h.trim_matches(['[', ']']).to_owned(),
                    u.port_or_known_default(),
                ));
            }
        }
        query = tail
            .split_once('?')
            .map(|(_, q)| q.split('#').next().unwrap_or_default().to_owned())
            .unwrap_or_default();
    }
    let pg = matches!(kind, "postgres" | "postgresql") || scheme.starts_with("postgres");
    if pg && !query.is_empty() {
        let mut q_hosts = Vec::new();
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            match k.as_ref() {
                "host" | "hostaddr" => q_hosts.extend(
                    v.split(',')
                        .map(str::trim)
                        .filter(|h| !h.is_empty() && !h.starts_with('/'))
                        .map(str::to_owned),
                ),
                "port" => ports.extend(v.split(',').filter_map(|p| p.trim().parse::<u16>().ok())),
                _ => {}
            }
        }
        // A query host replaces the authority's for the connection; keep both, so the
        // check is never narrower than what the driver may dial.
        hosts.extend(q_hosts.into_iter().map(|h| (h, None)));
    }
    let fallback = default_port(kind);
    let found = !hosts.is_empty();
    for (h, p) in hosts {
        let mut candidates: Vec<u16> = ports.clone();
        if let Some(p) = p.or(fallback) {
            candidates.push(p);
        }
        for port in candidates {
            push(out, h.clone(), port);
        }
    }
    found
}

/// The server of an ADO.NET connection string (`Server=tcp:host,port;...`). False when it
/// names none.
fn ado_server(kind: &str, raw: &str, out: &mut Vec<(String, u16)>) -> bool {
    let mut found = false;
    for pair in raw.split(';') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        if !matches!(
            k.as_str(),
            "server" | "data source" | "address" | "addr" | "network address"
        ) {
            continue;
        }
        let v = v.trim().trim_matches(['"', '\'']);
        let v = v.strip_prefix("tcp:").unwrap_or(v);
        let (host, port) = match v.split_once(',') {
            Some((h, p)) => (h, p.trim().parse().ok()),
            None => (v, None),
        };
        // `host\instance` names an instance on that host.
        let host = host.split('\\').next().unwrap_or(host).trim();
        let host = if matches!(host, "." | "(local)") {
            "localhost"
        } else {
            host
        };
        if host.is_empty() {
            continue;
        }
        found = true;
        if let Some(p) = port.or_else(|| default_port(kind)) {
            push(out, host.trim_matches(['[', ']']).to_owned(), p);
        }
    }
    found
}

/// A Unix socket path or `unix://` URL: local, nothing to check.
fn is_socket_only(raw: &str) -> bool {
    raw.starts_with('/') || raw.starts_with("unix:")
}

/// The placeholder host for a value no address could be read from: stable for the same
/// value, so a saved connection keeps matching itself, and in the reserved `.invalid`
/// domain, so no host rule allows it.
fn unreadable(raw: &str) -> String {
    // FNV-1a: stable across runs and builds.
    let hash = raw.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("unreadable-{hash:016x}.invalid")
}

fn push(out: &mut Vec<(String, u16)>, host: String, port: u16) {
    if port != 0 && !host.is_empty() && !out.iter().any(|(a, p)| *a == host && *p == port) {
        out.push((host, port));
    }
}

/// `host`, in brackets when it is an IPv6 address.
pub(crate) fn bracket(host: &str) -> String {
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

/// Ask the guard's `forbid_insecure_tls` about connection `name` to `addrs` when it skips
/// TLS certificate checks (RIGEL-AUDIT-099); call it after [`check_connect`] passed the
/// hosts, and only for such a connection.
pub fn check_insecure_tls(
    guard: Option<&dyn SendGuard>,
    name: &str,
    addrs: &[(String, u16)],
) -> Result<(), String> {
    let Some(g) = guard else { return Ok(()) };
    for (h, p) in addrs {
        g.check_op("connect-insecure", &connect_url(h, *p))
            .map_err(|e| format!("connection `{name}` to {h}:{p} refused by policy: {e}"))?;
    }
    Ok(())
}

/// Ask the guard's address rules (`no_private_networks`, `deny_cidrs`) about every IP
/// connection `name` will dial (RIGEL-AUDIT-081). `dialed` are the addresses after `[hosts]`
/// aliases; a name in it is resolved here (literal IPs are judged as they are), and an
/// aliased IP is judged under the `configured` host it stands for, so host-scoped rules
/// still apply. Fails closed when a name cannot be resolved. Without an address rule
/// nothing is looked up. The driver resolves again when it dials: a DNS answer that changes
/// in between is not seen (aliases and literal IPs do not change).
pub async fn check_dialed(
    guard: Option<&dyn SendGuard>,
    name: &str,
    configured: &[(String, u16)],
    dialed: impl FnOnce() -> Result<Vec<(String, u16)>, String>,
    aliases: &rigel_model::hosts::HostAliases,
) -> Result<(), String> {
    // A connection is judged as a `GET`, as `check_op("connect")` judges its host.
    let Some(filter) = guard.and_then(|g| g.address_filter("GET")) else {
        return Ok(());
    };
    for (h, p) in &dialed()? {
        let (ips, label) = match h.parse::<std::net::IpAddr>() {
            Ok(ip) => {
                let label = configured
                    .iter()
                    .find(|(c, _)| aliases.lookup(c) == Some(ip))
                    .map_or(h.as_str(), |(c, _)| c.as_str());
                (vec![ip], label)
            }
            Err(_) => (
                resolve(h, *p).await.map_err(|e| {
                    format!(
                        "connection `{name}` to {h}:{p} refused: cannot resolve {h} to check it \
                     against the policy's address rules ({e})"
                    )
                })?,
                h.as_str(),
            ),
        };
        for ip in ips {
            filter.check(label, ip).map_err(|e| {
                format!("connection `{name}` to {label}:{p} refused by policy: {e}")
            })?;
        }
    }
    Ok(())
}

/// The addresses `host` resolves to, looked up off the async threads.
async fn resolve(host: &str, port: u16) -> Result<Vec<std::net::IpAddr>, String> {
    use std::net::ToSocketAddrs;
    let target = (host.to_owned(), port);
    let ips: Vec<std::net::IpAddr> = tokio::task::spawn_blocking(move || {
        target
            .to_socket_addrs()
            .map(|a| a.map(|s| s.ip()).collect())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    if ips.is_empty() {
        return Err("no addresses".into());
    }
    Ok(ips)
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
        assert!(addresses("sqlite", &table("url = \"sqlite:data.db\"")).is_empty());
        assert_eq!(
            addresses("nats", &table("servers = \"nats://a:4222,nats://b\"")),
            vec![("a".into(), 4222), ("b".into(), 4222)]
        );
    }

    /// RIGEL-AUDIT-077: the hosts a connection string reaches are read the way the drivers
    /// read them, and a string with no readable host fails closed.
    #[test]
    fn connection_strings_cannot_hide_their_host() {
        let a = |kind: &str, url: &str| addresses(kind, &table(&format!("url = {url:?}")));
        // PostgreSQL honours query-string hosts and ports over the authority.
        assert_eq!(
            a("postgres", "postgres://u:p@good:5432/d?host=evil&port=6543"),
            vec![
                ("good".into(), 6543),
                ("good".into(), 5432),
                ("evil".into(), 6543),
                ("evil".into(), 5432)
            ]
        );
        assert!(
            a("postgres", "postgres://u@good/d?hostaddr=10.1.2.3")
                .contains(&("10.1.2.3".into(), 5432))
        );
        // Every host of a multi-host URL.
        assert_eq!(
            a("mongodb", "mongodb://u:p@a:27017,b:27018/db?replicaSet=r"),
            vec![("a".into(), 27017), ("b".into(), 27018)]
        );
        // ADO.NET strings, as SQL Server reads them.
        assert_eq!(
            a(
                "mssql",
                "Server=tcp:evil.example,1500;User Id=sa;Password=x"
            ),
            vec![("evil.example".into(), 1500)]
        );
        assert_eq!(
            a("mssql", "Data Source=sql01\\INST;Database=d"),
            vec![("sql01".into(), 1433)]
        );
        // Unreadable: a stable placeholder no host rule allows; unix sockets are local.
        let odd = a("mssql", "User Id=sa;Password=x");
        let odd2 = a("mssql", "User Id=sa;Password=x");
        assert_eq!(odd, odd2);
        assert!(odd[0].0.ends_with(".invalid"), "{odd:?}");
        assert_ne!(odd, a("mssql", "User Id=sb;Password=y"));
        assert!(a("redis", "unix:///tmp/redis.sock").is_empty());
        assert!(a("postgres", "postgres://u@%2Ftmp/d").is_empty());
        // A URL kept in a secret: no made-up local default.
        assert!(addresses("postgres", &table("url_var = \"DB_URL\"")).is_empty());
        assert!(addresses("redis", &table("url_env = \"REDIS_URL\"")).is_empty());
        // Endpoints under `[options]` (DynamoDB Local) and local defaults.
        assert_eq!(
            addresses(
                "dynamodb",
                &table("[options]\nendpoint = \"http://ddb.local:8000\"")
            ),
            vec![("ddb.local".into(), 8000)]
        );
        assert!(addresses("dynamodb", &table("[options]\nregion = \"us-east-1\"")).is_empty());
        assert_eq!(
            addresses("redis", &table("database = \"0\"")),
            vec![("127.0.0.1".into(), 6379)]
        );
        assert_eq!(
            addresses("postgres", &table("database = \"d\"")),
            vec![("localhost".into(), 5432)]
        );
    }
}
