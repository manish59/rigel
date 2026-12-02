//! DNS lookups with record data and TTLs.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::time::{Duration, Instant};

use hickory_resolver::TokioResolver;
use hickory_resolver::config::{ConnectionConfig, NameServerConfig, ResolveHosts, ResolverConfig};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::proto::rr::{RData, RecordType};
use serde::Serialize;

/// One answer record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DnsRecord {
    /// Owner name.
    pub name: String,
    /// Record type (`A`, `MX`, ...).
    #[serde(rename = "type")]
    pub rtype: String,
    /// Time to live in seconds.
    pub ttl: u32,
    /// Presentation form of the record data.
    pub data: String,
    /// MX preference or SRV priority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<u16>,
    /// SRV weight.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<u16>,
    /// SRV port.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// Result of a DNS query. `status` is `ok`, `nodata`, `nxdomain` or `error`.
#[derive(Debug, Clone, Serialize)]
pub struct DnsResult {
    /// Name queried.
    pub name: String,
    /// Record type queried.
    #[serde(rename = "type")]
    pub rtype: String,
    /// Resolver address used (`system` when none was given).
    pub resolver: String,
    /// `ok`, `nodata`, `nxdomain` or `error`.
    pub status: String,
    /// True when at least one record of the queried type was returned.
    pub found: bool,
    /// Answer records (a CNAME chain is included).
    pub records: Vec<DnsRecord>,
    /// Smallest TTL among the answers.
    pub min_ttl: Option<u32>,
    /// Time taken in milliseconds.
    pub elapsed_ms: u64,
    /// Failure description when `status` is `error`.
    pub error: Option<String>,
}

/// Parse a record type name (case-insensitive); only the common ones are accepted.
pub fn parse_type(t: &str) -> Result<RecordType, String> {
    let up = t.trim().to_ascii_uppercase();
    match up.as_str() {
        "A" | "AAAA" | "CNAME" | "MX" | "TXT" | "NS" | "SRV" | "CAA" | "SOA" | "PTR" => {
            RecordType::from_str(&up).map_err(|e| e.to_string())
        }
        _ => Err(format!(
            "unsupported DNS record type {t:?} (A, AAAA, CNAME, MX, TXT, NS, SRV, CAA, SOA, PTR)"
        )),
    }
}

/// Parse `ip` or `ip:port` / `[v6]:port` into a socket address (default port 53).
pub fn parse_resolver(s: &str) -> Result<SocketAddr, String> {
    let s = s.trim();
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Ok(a);
    }
    s.trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .map(|ip| SocketAddr::new(ip, 53))
        .map_err(|_| format!("invalid resolver address {s:?} (expected IP or IP:port)"))
}

fn convert(r: &hickory_resolver::proto::rr::Record) -> DnsRecord {
    let (mut priority, mut weight, mut port) = (None, None, None);
    let data = match &r.data {
        RData::MX(m) => {
            priority = Some(m.preference);
            m.exchange.to_string()
        }
        RData::SRV(s) => {
            priority = Some(s.priority);
            weight = Some(s.weight);
            port = Some(s.port);
            s.target.to_string()
        }
        RData::TXT(t) => t
            .txt_data
            .iter()
            .map(|b| String::from_utf8_lossy(b))
            .collect::<String>(),
        other => other.to_string(),
    };
    DnsRecord {
        name: r.name.to_string(),
        rtype: r.record_type().to_string(),
        ttl: r.ttl,
        data,
        priority,
        weight,
        port,
    }
}

/// Query `name` for `rtype`, optionally through a specific resolver, within `timeout`.
pub async fn dns(
    name: &str,
    rtype: &str,
    resolver: Option<&str>,
    timeout: Duration,
) -> Result<DnsResult, String> {
    let record_type = parse_type(rtype)?;
    let mut builder = match resolver {
        Some(r) => {
            let addr = parse_resolver(r)?;
            let mut conns = vec![ConnectionConfig::udp(), ConnectionConfig::tcp()];
            for c in &mut conns {
                c.port = addr.port();
            }
            let cfg = ResolverConfig::from_name_servers(vec![NameServerConfig::new(
                addr.ip(),
                true,
                conns,
            )]);
            TokioResolver::builder_with_config(cfg, TokioRuntimeProvider::default())
        }
        None => TokioResolver::builder_tokio().map_err(|e| format!("system resolver: {e}"))?,
    };
    {
        let o = builder.options_mut();
        o.timeout = timeout;
        o.attempts = 1;
        o.cache_size = 0;
        o.use_hosts_file = ResolveHosts::Never;
    }
    let resolver_ref = builder.build().map_err(|e| e.to_string())?;
    let started = Instant::now();
    let fqdn = if name.ends_with('.') {
        name.to_owned()
    } else {
        format!("{name}.")
    };
    let out = tokio::time::timeout(
        timeout + Duration::from_millis(500),
        resolver_ref.lookup(fqdn, record_type),
    )
    .await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let base = DnsResult {
        name: name.to_owned(),
        rtype: record_type.to_string(),
        resolver: resolver.unwrap_or("system").to_owned(),
        status: "ok".into(),
        found: false,
        records: vec![],
        min_ttl: None,
        elapsed_ms,
        error: None,
    };
    Ok(match out {
        Ok(Ok(l)) => {
            let records: Vec<DnsRecord> = l.answers().iter().map(convert).collect();
            let found = records.iter().any(|r| r.rtype == base.rtype);
            DnsResult {
                found,
                min_ttl: records.iter().map(|r| r.ttl).min(),
                status: if found { "ok" } else { "nodata" }.into(),
                records,
                ..base
            }
        }
        Ok(Err(e)) if e.is_nx_domain() => DnsResult {
            status: "nxdomain".into(),
            ..base
        },
        Ok(Err(e)) if e.is_no_records_found() => DnsResult {
            status: "nodata".into(),
            ..base
        },
        Ok(Err(e)) => DnsResult {
            status: "error".into(),
            error: Some(e.to_string()),
            ..base
        },
        Err(_) => DnsResult {
            status: "error".into(),
            error: Some(format!("timed out after {} ms", timeout.as_millis())),
            ..base
        },
    })
}
