//! Per-environment host aliases (`[hosts]` in an environment file).
//!
//! ```toml
//! # environments/local.toml
//! [hosts]
//! kafka = "127.0.0.1"
//! "api.myapp.local" = "127.0.0.1"
//! "*.myapp.local" = "127.0.0.1"
//! ```
//!
//! An alias answers a host name with an IP address, for Rigel's own connections only (HTTP,
//! Kafka, MongoDB, Redis). The name stays the name on the wire: the HTTP `Host` header and
//! the TLS server name keep `api.myapp.local`. Nothing is written to the system hosts file.
//! A key is a host name (case-insensitive) or `*.suffix` for every name below `suffix`; an
//! exact name wins over a wildcard.

use std::collections::BTreeMap;
use std::net::IpAddr;

/// The aliases of one environment, ready to look up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostAliases {
    exact: BTreeMap<String, IpAddr>,
    /// `(".suffix", ip)`, longest suffix first.
    wildcard: Vec<(String, IpAddr)>,
}

impl HostAliases {
    /// Build from an environment's `[hosts]` table.
    pub fn new(table: &BTreeMap<String, IpAddr>) -> Self {
        let mut exact = BTreeMap::new();
        let mut wildcard = Vec::new();
        for (k, ip) in table {
            let k = k.trim().to_ascii_lowercase();
            match k.strip_prefix('*') {
                Some(rest) if rest.starts_with('.') && rest.len() > 1 => {
                    wildcard.push((rest.to_owned(), *ip));
                }
                _ if !k.is_empty() && !k.starts_with('*') => {
                    exact.insert(k, *ip);
                }
                _ => {}
            }
        }
        wildcard.sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));
        Self { exact, wildcard }
    }

    /// No aliases.
    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.wildcard.is_empty()
    }

    /// A stable text of every alias, for cache keys: equal aliases give equal text.
    pub fn fingerprint(&self) -> String {
        let mut out = String::new();
        for (h, ip) in &self.exact {
            out.push_str(&format!("{h}={ip};"));
        }
        for (s, ip) in &self.wildcard {
            out.push_str(&format!("*{s}={ip};"));
        }
        out
    }

    /// The address `host` is mapped to, if any. `host` is a bare name (no port); a trailing
    /// dot and letter case are ignored.
    pub fn lookup(&self, host: &str) -> Option<IpAddr> {
        if self.is_empty() {
            return None;
        }
        let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if let Some(ip) = self.exact.get(&h) {
            return Some(*ip);
        }
        self.wildcard
            .iter()
            .find(|(suffix, _)| h.len() > suffix.len() && h.ends_with(suffix.as_str()))
            .map(|(_, ip)| *ip)
    }

    /// Rewrite `host:port` (or a bare `host`) to `ip:port` when `host` is aliased. IPv6
    /// results are bracketed. `None` when the host is not aliased.
    pub fn map_addr(&self, addr: &str) -> Option<String> {
        let (host, port) = split_host_port(addr);
        let ip = self.lookup(host)?;
        Some(match (ip, port) {
            (IpAddr::V6(v6), Some(p)) => format!("[{v6}]:{p}"),
            (ip, Some(p)) => format!("{ip}:{p}"),
            (ip, None) => ip.to_string(),
        })
    }

    /// Rewrite each entry of a comma-separated server list (`a:9092,b:9092`); the second
    /// value says whether anything changed.
    pub fn map_list(&self, list: &str) -> (String, bool) {
        let mut changed = false;
        let out: Vec<String> = list
            .split(',')
            .map(|a| match self.map_addr(a.trim()) {
                Some(m) => {
                    changed = true;
                    m
                }
                None => a.trim().to_owned(),
            })
            .collect();
        (out.join(","), changed)
    }
}

/// Split `host:port`, `[v6]:port`, or a bare host into the host and an optional port.
pub fn split_host_port(addr: &str) -> (&str, Option<&str>) {
    let a = addr.trim();
    if let Some(rest) = a.strip_prefix('[')
        && let Some((h, tail)) = rest.split_once(']')
    {
        return (h, tail.strip_prefix(':'));
    }
    match a.rsplit_once(':') {
        // More than one colon without brackets is a bare IPv6 address.
        Some((h, p)) if !h.contains(':') && p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (a, None),
    }
}

/// A host key as TOML writes it: bare when plain, else quoted.
fn toml_key(host: &str) -> String {
    if !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        host.to_owned()
    } else {
        format!("\"{}\"", host.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Add `host = "ip"` to the `[hosts]` table of environment file text, keeping everything
/// else (comments, order) as it is. An existing entry for `host` is replaced.
pub fn with_alias(text: &str, host: &str, ip: IpAddr) -> String {
    let key = toml_key(&host.trim().to_ascii_lowercase());
    let line = format!("{key} = \"{ip}\"");
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let header = lines.iter().position(|l| l.trim() == "[hosts]");
    match header {
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("[hosts]".into());
            lines.push(line);
        }
        Some(h) => {
            let end = lines[h + 1..]
                .iter()
                .position(|l| l.trim_start().starts_with('['))
                .map_or(lines.len(), |n| h + 1 + n);
            let existing = (h + 1..end).find(|&i| {
                lines[i].split_once('=').is_some_and(|(k, _)| {
                    k.trim().trim_matches('"').eq_ignore_ascii_case(host.trim())
                })
            });
            match existing {
                Some(i) => lines[i] = line,
                None => lines.insert(h + 1, line),
            }
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Map `host` to `ip` in the saved environment `env_name` of the project of `root`
/// (`environments/<env>.toml`). Returns the file written.
pub fn add_alias_to_environment(
    root: &std::path::Path,
    env_name: &str,
    host: &str,
    ip: IpAddr,
) -> Result<std::path::PathBuf, crate::fs::FsError> {
    let dir = crate::project::context_for(root)?.env_dir;
    let path = crate::fs::environment_files(&dir)?
        .into_iter()
        .find(|(e, _)| e.name == env_name)
        .map(|(_, p)| p)
        .unwrap_or_else(|| dir.join(format!("{}.toml", crate::fs::slugify(env_name))));
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    crate::fs::atomic_write(&path, with_alias(&text, host, ip).as_bytes())?;
    Ok(path)
}

/// The line to add to the system hosts file to make `host` resolve to `ip` (`127.0.0.1 kafka`).
pub fn hosts_file_line(host: &str, ip: IpAddr) -> String {
    format!("{ip} {host}")
}

/// Plain-text message for a host name this computer cannot resolve; `what` names the
/// service that announced it (`broker`, `replica set member`, `cluster node`).
pub fn unresolvable_message(host: &str, port: Option<&str>, what: &str) -> String {
    let at = match port {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    format!("The {what} says it is at {at}, which this computer can't find.")
}

/// A host name a service announced (a Kafka broker's advertised address, a replica-set
/// member, a Redis cluster node) that this computer cannot resolve. The Display text is the
/// plain message; the fields let a UI offer "Map `host` to 127.0.0.1 for this environment".
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", unresolvable_message(host, port.as_deref(), what))]
pub struct UnresolvableHost {
    /// The host name that did not resolve.
    pub host: String,
    /// The port it was announced with, when known.
    pub port: Option<String>,
    /// Who announced it: `broker`, `replica set member` or `cluster node`.
    pub what: String,
}

impl UnresolvableHost {
    /// A broker announced `host` (and maybe `port`).
    pub fn new(host: &str, port: Option<&str>, what: &str) -> Self {
        Self {
            host: host.to_owned(),
            port: port.map(str::to_owned),
            what: what.to_owned(),
        }
    }

    /// Whether `host` is an address that can only fail to resolve by being absent (not an IP
    /// literal, not empty).
    fn plausible(host: &str) -> bool {
        !host.is_empty() && host.parse::<IpAddr>().is_err()
    }

    /// Read a librdkafka error text such as
    /// `kafka:9092/1: Failed to resolve 'kafka:9092': Name or service not known`.
    pub fn from_kafka_text(text: &str) -> Option<Self> {
        let start = text.find("Failed to resolve '")? + "Failed to resolve '".len();
        let addr = &text[start..start + text[start..].find('\'')?];
        let (host, port) = split_host_port(addr);
        Self::plausible(host).then(|| Self::new(host, port, "broker"))
    }

    /// Read a MongoDB server-selection error such as
    /// `Server: mongo2:27017, Type: Unknown, Error: failed to lookup address information:
    /// Name or service not known`: a replica-set member announced a name that does not resolve.
    pub fn from_mongo_text(text: &str) -> Option<Self> {
        for marker in ["Server: ", "Address: "] {
            let mut rest = text;
            while let Some(i) = rest.find(marker) {
                rest = &rest[i + marker.len()..];
                let end = rest.find(',').unwrap_or(rest.len());
                let seg_end = rest.find(marker).unwrap_or(rest.len());
                let seg = &rest[..seg_end];
                let lookup = [
                    "failed to lookup address",
                    "Name or service not known",
                    "nodename nor servname",
                    "No such host",
                    "no such host",
                ]
                .iter()
                .any(|m| seg.contains(m));
                if lookup {
                    let (host, port) = split_host_port(&rest[..end]);
                    if Self::plausible(host) {
                        return Some(Self::new(host, port, "replica set member"));
                    }
                }
            }
        }
        None
    }

    /// Read the plain message back (`The broker says it is at kafka:9092, which this
    /// computer can't find.`) from a UI error line.
    pub fn from_message(text: &str) -> Option<Self> {
        let t = text.trim();
        let start = t.find("The ")?;
        let t = &t[start + 4..];
        let (what, rest) = t.split_once(" says it is at ")?;
        let (addr, _) = rest.split_once(", which this computer can't find.")?;
        let (host, port) = split_host_port(addr);
        Self::plausible(host).then(|| Self::new(host, port, what))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aliases() -> HostAliases {
        let mut t = BTreeMap::new();
        t.insert("kafka".into(), "127.0.0.1".parse().unwrap());
        t.insert("API.myapp.local".into(), "127.0.0.2".parse().unwrap());
        t.insert("*.myapp.local".into(), "127.0.0.3".parse().unwrap());
        t.insert("v6".into(), "::1".parse().unwrap());
        HostAliases::new(&t)
    }

    #[test]
    fn exact_wins_over_wildcard_and_case_is_ignored() {
        let a = aliases();
        assert_eq!(a.lookup("kafka"), Some("127.0.0.1".parse().unwrap()));
        assert_eq!(a.lookup("Kafka."), Some("127.0.0.1".parse().unwrap()));
        assert_eq!(
            a.lookup("api.myapp.local"),
            Some("127.0.0.2".parse().unwrap())
        );
        assert_eq!(
            a.lookup("db.myapp.local"),
            Some("127.0.0.3".parse().unwrap())
        );
        assert_eq!(a.lookup("myapp.local"), None);
        assert_eq!(a.lookup("evilmyapp.local"), None);
        assert_eq!(a.lookup("other"), None);
    }

    #[test]
    fn addresses_are_rewritten_with_their_ports() {
        let a = aliases();
        assert_eq!(a.map_addr("kafka:9092").as_deref(), Some("127.0.0.1:9092"));
        assert_eq!(a.map_addr("v6:6379").as_deref(), Some("[::1]:6379"));
        assert_eq!(a.map_addr("kafka").as_deref(), Some("127.0.0.1"));
        assert_eq!(a.map_addr("other:1"), None);
        assert_eq!(
            a.map_list("kafka:9092, other:9092"),
            ("127.0.0.1:9092,other:9092".to_owned(), true)
        );
        assert!(!a.map_list("other:9092").1);
    }

    #[test]
    fn an_alias_is_added_without_touching_the_rest() {
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let base = "# local\nname = \"local\"\n\n[[variables]]\nkey = \"a\"\nvalue = \"1\"\n";
        let once = with_alias(base, "kafka", ip);
        assert!(once.starts_with(base));
        assert!(once.ends_with("[hosts]\nkafka = \"127.0.0.1\"\n"));
        let twice = with_alias(&once, "api.myapp.local", ip);
        assert!(twice.contains("[hosts]\n\"api.myapp.local\" = \"127.0.0.1\"\nkafka"));
        let replaced = with_alias(&twice, "kafka", "10.0.0.5".parse().unwrap());
        assert_eq!(replaced.matches("kafka").count(), 1);
        assert!(replaced.contains("kafka = \"10.0.0.5\""));
        // The result still parses as an environment.
        let t: toml::Table = toml::from_str(&replaced).unwrap();
        assert_eq!(t["hosts"]["kafka"].as_str(), Some("10.0.0.5"));
    }

    #[test]
    fn environment_files_carry_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.toml");
        std::fs::write(
            &path,
            "name = \"local\"\n[hosts]\nkafka = \"127.0.0.1\"\n\"*.app.local\" = \"::1\"\n",
        )
        .unwrap();
        let env = crate::fs::load_environment(&path).unwrap();
        assert_eq!(
            env.host_aliases().lookup("kafka"),
            Some("127.0.0.1".parse().unwrap())
        );
        assert_eq!(
            env.host_aliases().lookup("x.app.local"),
            Some("::1".parse().unwrap())
        );
        // Saved again, the aliases survive.
        crate::fs::save_environment_file(&path, &env).unwrap();
        assert_eq!(crate::fs::load_environment(&path).unwrap().hosts, env.hosts);
        // A value that is not an address is an error naming the file.
        std::fs::write(&path, "[hosts]\nkafka = \"not-an-ip\"\n").unwrap();
        let e = crate::fs::load_environment(&path).unwrap_err().to_string();
        assert!(e.contains("local.toml"), "{e}");
    }

    #[test]
    fn host_and_port_split() {
        assert_eq!(split_host_port("h:80"), ("h", Some("80")));
        assert_eq!(split_host_port("[::1]:80"), ("::1", Some("80")));
        assert_eq!(split_host_port("::1"), ("::1", None));
        assert_eq!(split_host_port("h"), ("h", None));
    }

    #[test]
    fn unresolvable_hosts_are_read_from_error_text() {
        let e = UnresolvableHost::from_kafka_text(
            "kafka:9092/1: Failed to resolve 'kafka:9092': Name or service not known (after 3ms)",
        )
        .unwrap();
        assert_eq!(
            (e.host.as_str(), e.port.as_deref()),
            ("kafka", Some("9092"))
        );
        assert_eq!(
            e.to_string(),
            "The broker says it is at kafka:9092, which this computer can't find."
        );
        assert_eq!(UnresolvableHost::from_message(&e.to_string()), Some(e));
        assert_eq!(
            UnresolvableHost::from_message(
                "Failed: The broker says it is at b1.internal, which this computer can't find."
            )
            .map(|e| e.host),
            Some("b1.internal".to_owned())
        );
        assert!(
            UnresolvableHost::from_kafka_text("Failed to resolve '10.0.0.1:9092': x").is_none()
        );
        assert!(UnresolvableHost::from_message("connection refused").is_none());
        let m = UnresolvableHost::from_mongo_text(
            "Server selection timeout: No available servers. Topology: { Type: ReplicaSetNoPrimary, Servers: [ { Address: mongo2:27017, Type: Unknown, Error: failed to lookup address information: Name or service not known } ] }",
        );
        assert_eq!(m.map(|e| e.host), Some("mongo2".to_owned()));
        let m = UnresolvableHost::from_mongo_text(
            "Server: mongo2:27017, Type: Unknown, Error: failed to lookup address information: Name or service not known",
        )
        .unwrap();
        assert_eq!(
            m.to_string(),
            "The replica set member says it is at mongo2:27017, which this computer can't find."
        );
    }

    #[test]
    fn messages_are_plain() {
        assert_eq!(
            unresolvable_message("kafka", Some("9092"), "broker"),
            "The broker says it is at kafka:9092, which this computer can't find."
        );
        assert_eq!(
            hosts_file_line("kafka", "127.0.0.1".parse().unwrap()),
            "127.0.0.1 kafka"
        );
    }
}
