//! `localhost` brokers: try every address the name resolves to, so a Docker port bound on
//! IPv4 only is not lost to a refused `::1`, and a failure names the address that failed.
//!
//! Only a host the user wrote as `localhost` is touched; any other name goes to librdkafka
//! as written.

use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Longest one address may take to accept a connection.
pub const PER_ADDRESS: Duration = Duration::from_secs(2);

/// One resolved address and whether a TCP connection to it worked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddrProbe {
    /// The address tried.
    pub addr: SocketAddr,
    /// `None` when it accepted; otherwise why it did not.
    pub error: Option<String>,
}

/// Connect to every address `host:port` resolves to (blocking; run it on the blocking pool).
/// A name that does not resolve at all gives an empty list.
pub fn probe(host: &str, port: u16, per: Duration) -> Vec<AddrProbe> {
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return Vec::new();
    };
    addrs
        .map(|addr| AddrProbe {
            addr,
            error: TcpStream::connect_timeout(&addr, per).err().map(|e| {
                if e.kind() == std::io::ErrorKind::TimedOut {
                    "timed out".to_owned()
                } else {
                    e.to_string()
                }
            }),
        })
        .collect()
}

/// The `broker.address.family` that avoids a dead address: `v4` when only IPv4 answered and
/// IPv6 failed, `v6` the other way round, `None` when both work, both fail or one family
/// does not resolve (nothing to avoid).
pub fn family_for(results: &[AddrProbe]) -> Option<&'static str> {
    let seen = |v4: bool, ok: bool| {
        results
            .iter()
            .any(|p| p.addr.is_ipv4() == v4 && p.error.is_none() == ok)
    };
    match (seen(true, true), seen(false, true)) {
        (true, false) if seen(false, false) => Some("v4"),
        (false, true) if seen(true, false) => Some("v6"),
        _ => None,
    }
}

/// "could not reach localhost:29092: 127.0.0.1:29092 (Connection refused), ..." naming
/// every address tried. The text holds addresses and OS reasons only.
pub fn failure_text(host: &str, port: u16, results: &[AddrProbe]) -> String {
    if results.is_empty() {
        return format!("could not resolve {host}:{port} to any address");
    }
    let tried: Vec<String> = results
        .iter()
        .map(|p| format!("{} ({})", p.addr, p.error.as_deref().unwrap_or("reachable")))
        .collect();
    format!("could not reach {host}:{port}: {}", tried.join(", "))
}

/// Split a bootstrap entry (`localhost:29092`, `PLAINTEXT://localhost:29092`) into host and
/// port when the host is `localhost` (any letter case).
pub fn localhost_entry(entry: &str) -> Option<(&str, u16)> {
    let e = entry.trim();
    let e = e.split_once("://").map_or(e, |(_, rest)| rest);
    let (host, port) = e.rsplit_once(':')?;
    host.eq_ignore_ascii_case("localhost")
        .then(|| port.parse().ok())
        .flatten()
        .map(|p| (host, p))
}

/// What probing a bootstrap list decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// Leave the configuration alone.
    Keep,
    /// Set `broker.address.family` to this.
    Family(&'static str),
    /// Every entry is `localhost` and none could be reached; the text says which addresses
    /// failed. A diagnostic only: the caller carries on and adds it to a later failure.
    Unreachable(String),
}

/// Probe the `localhost` entries of `bootstrap` (blocking) and decide what to do.
pub fn settle(bootstrap: &str, per: Duration) -> Settled {
    let entries: Vec<&str> = bootstrap
        .split(',')
        .filter(|e| !e.trim().is_empty())
        .collect();
    let locals: Vec<(&str, u16)> = entries.iter().filter_map(|e| localhost_entry(e)).collect();
    if locals.is_empty() {
        return Settled::Keep;
    }
    let mut families = Vec::new();
    let mut failures = Vec::new();
    for (host, port) in &locals {
        let r = probe(host, *port, per);
        if r.iter().all(|p| p.error.is_some()) {
            failures.push(failure_text(host, *port, &r));
        }
        families.push(family_for(&r));
    }
    // Other brokers may still answer: only an all-localhost list that is all dead is
    // reported, and the family is only forced when every entry is `localhost`.
    if failures.len() == entries.len() {
        return Settled::Unreachable(failures.join("; "));
    }
    if locals.len() != entries.len() {
        return Settled::Keep;
    }
    match families.first().copied().flatten() {
        Some(f) if families.iter().all(|x| *x == Some(f)) => Settled::Family(f),
        _ => Settled::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn ok(addr: &str) -> AddrProbe {
        AddrProbe {
            addr: addr.parse().unwrap(),
            error: None,
        }
    }
    fn bad(addr: &str) -> AddrProbe {
        AddrProbe {
            addr: addr.parse().unwrap(),
            error: Some("Connection refused".into()),
        }
    }

    #[test]
    fn family_avoids_only_a_dead_family() {
        assert_eq!(family_for(&[bad("[::1]:9"), ok("127.0.0.1:9")]), Some("v4"));
        assert_eq!(family_for(&[ok("[::1]:9"), bad("127.0.0.1:9")]), Some("v6"));
        assert_eq!(family_for(&[ok("[::1]:9"), ok("127.0.0.1:9")]), None);
        assert_eq!(family_for(&[bad("[::1]:9"), bad("127.0.0.1:9")]), None);
        assert_eq!(family_for(&[ok("127.0.0.1:9")]), None);
    }

    #[test]
    fn only_a_localhost_host_is_taken() {
        assert_eq!(
            localhost_entry("localhost:29092"),
            Some(("localhost", 29092))
        );
        assert_eq!(
            localhost_entry("PLAINTEXT://LocalHost:9092"),
            Some(("LocalHost", 9092))
        );
        assert_eq!(localhost_entry("127.0.0.1:29092"), None);
        assert_eq!(localhost_entry("kafka.internal:9092"), None);
        assert_eq!(localhost_entry("localhost"), None);
    }

    #[test]
    fn failure_text_names_every_address() {
        let t = failure_text(
            "localhost",
            29092,
            &[bad("[::1]:29092"), bad("127.0.0.1:29092")],
        );
        assert!(
            t.contains("[::1]:29092") && t.contains("127.0.0.1:29092"),
            "{t}"
        );
        assert!(t.starts_with("could not reach localhost:29092"));
    }

    #[test]
    fn a_listener_on_127_0_0_1_is_found_through_localhost() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let r = probe("localhost", port, Duration::from_secs(2));
        // `localhost` may resolve to ::1 first (refused: nothing listens there) or only to
        // 127.0.0.1; either way the IPv4 address answers.
        assert!(
            r.iter().any(|p| p.addr.is_ipv4() && p.error.is_none()),
            "{r:?}"
        );
        assert!(matches!(
            settle(&format!("localhost:{port}"), Duration::from_secs(2)),
            Settled::Keep | Settled::Family("v4")
        ));
    }

    #[test]
    fn a_mixed_list_never_forces_a_family() {
        // Only `localhost` entries are probed; a family is set only when all entries are.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let list = format!("localhost:{port},kafka.invalid:9092");
        assert_eq!(settle(&list, Duration::from_secs(2)), Settled::Keep);
    }

    #[test]
    fn a_dead_list_reports_each_address_it_tried() {
        // Pure: the text names every address and why it failed.
        let t = failure_text("localhost", 1, &[bad("[::1]:1"), bad("127.0.0.1:1")]);
        assert!(t.contains("[::1]:1 (Connection refused)"), "{t}");
        assert!(t.contains("127.0.0.1:1 (Connection refused)"), "{t}");
        assert_eq!(
            failure_text("localhost", 1, &[]),
            "could not resolve localhost:1 to any address"
        );
    }

    #[test]
    fn other_hosts_are_left_alone() {
        assert_eq!(
            settle("kafka.invalid:9092", Duration::from_millis(50)),
            Settled::Keep
        );
    }
}
