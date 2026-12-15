//! Host, CIDR and glob matching: IPv6, IPv4-mapped addresses and IDN aware.

use std::net::{IpAddr, Ipv4Addr};

/// Glob match with `*` (any run of characters, dots included), case-insensitive.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Turn an IPv4-mapped IPv6 address into the IPv4 it stands for.
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// An IP range such as `10.0.0.0/8` or `fd00::/8` (a bare IP is a /32 or /128).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// Parse `addr/prefix` or a bare address.
    pub fn parse(s: &str) -> Result<Cidr, String> {
        let s = s.trim();
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let a = a.trim_start_matches('[').trim_end_matches(']');
        let parsed: IpAddr = a.parse().map_err(|_| format!("invalid CIDR {s:?}"))?;
        let addr = normalize_ip(parsed);
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let mapped = addr.is_ipv4() && parsed.is_ipv6();
        let prefix = match p {
            None => max,
            Some(p) => {
                let n: u8 = p.parse().map_err(|_| format!("invalid CIDR {s:?}"))?;
                // A mapped IPv6 prefix (/96../128) counts in IPv4 bits.
                if mapped { n.saturating_sub(96) } else { n }
            }
        };
        if prefix > max {
            return Err(format!("invalid CIDR {s:?}: prefix too long"));
        }
        Ok(Cidr { addr, prefix })
    }

    /// Does the range contain `ip`? IPv4-mapped IPv6 addresses count as IPv4.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, normalize_ip(ip)) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                let m = mask32(self.prefix);
                u32::from(a) & m == u32::from(b) & m
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                let m = mask128(self.prefix);
                u128::from(a) & m == u128::from(b) & m
            }
            _ => false,
        }
    }
}

fn mask32(p: u8) -> u32 {
    if p == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(p))
    }
}

fn mask128(p: u8) -> u128 {
    if p == 0 {
        0
    } else {
        u128::MAX << (128 - u32::from(p))
    }
}

fn private_v4(a: Ipv4Addr) -> bool {
    let o = a.octets();
    a.is_loopback()
        || a.is_private()
        || a.is_link_local()
        || a.is_unspecified()
        || a.is_broadcast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 carrier-grade NAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 benchmarking
}

/// Loopback, RFC 1918, link-local (cloud metadata), CGNAT, unique-local and
/// other non-public addresses, including IPv4 embedded in IPv6.
pub fn is_private_ip(ip: IpAddr) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(a) => private_v4(a),
        IpAddr::V6(a) => {
            let s = a.segments();
            // ::/96 (unspecified, loopback, IPv4-compatible) is never public.
            if s[..6].iter().all(|x| *x == 0) {
                return true;
            }
            // NAT64 64:ff9b::/96 and 6to4 2002::/16 embed an IPv4 address.
            if s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|x| *x == 0) {
                let v4 =
                    Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
                return private_v4(v4);
            }
            if s[0] == 0x2002 {
                let v4 =
                    Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8);
                return private_v4(v4);
            }
            (s[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local (deprecated)
        }
    }
}

/// Names that only resolve inside a private network: `localhost`, `*.local`,
/// `*.internal`, and single-label names (resolved through a search domain).
pub fn is_private_name(name: &str) -> bool {
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    n == "localhost"
        || !n.contains('.')
        || [
            "localhost",
            "local",
            "internal",
            "localdomain",
            "lan",
            "intranet",
            "corp",
            "home.arpa",
        ]
        .iter()
        .any(|s| n.ends_with(&format!(".{s}")))
}

/// `host` as an IPv4 address under the URL standard's rules (`127.1`, `0x7f.0.0.1`,
/// `2130706433`), which system resolvers accept too; `None` for a name.
fn whatwg_ipv4(host: &str) -> Option<std::net::Ipv4Addr> {
    match url::Url::parse(&format!("http://{host}/")).ok()?.host()? {
        url::Host::Ipv4(a) => Some(a),
        _ => None,
    }
}

/// Host part of a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetHost {
    /// A domain name, lowercase, punycode, no trailing dot.
    Name(String),
    /// An IP literal (IPv4-mapped IPv6 already folded to IPv4).
    Ip(IpAddr),
}

/// Where a request goes: scheme, host and port, as far as known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Lowercase scheme, when known.
    pub scheme: Option<String>,
    /// Host.
    pub host: TargetHost,
    /// Port, including the scheme default, when known.
    pub port: Option<u16>,
}

impl Target {
    /// Target of an absolute URL (`None` if it has no host).
    pub fn parse(url: &str) -> Option<Target> {
        let u = url::Url::parse(url).ok()?;
        let host = match u.host()? {
            // A non-HTTP scheme leaves an IPv4 literal (`10.0.0.5`, `127.1`) unparsed: it is
            // still an address the driver will dial, not a name.
            url::Host::Domain(d) => {
                let d = d.trim_end_matches('.');
                match whatwg_ipv4(d) {
                    Some(a) => TargetHost::Ip(IpAddr::V4(a)),
                    None => TargetHost::Name(d.to_ascii_lowercase()),
                }
            }
            url::Host::Ipv4(a) => TargetHost::Ip(IpAddr::V4(a)),
            url::Host::Ipv6(a) => TargetHost::Ip(normalize_ip(IpAddr::V6(a))),
        };
        Some(Target {
            scheme: Some(u.scheme().to_ascii_lowercase()),
            host,
            port: u.port_or_known_default(),
        })
    }

    /// A target known only by host (no scheme or port).
    pub fn from_host(host: &str) -> Option<Target> {
        let h = host.trim().trim_start_matches('[').trim_end_matches(']');
        if h.is_empty() {
            return None;
        }
        let host = match h.parse::<IpAddr>() {
            Ok(ip) => TargetHost::Ip(normalize_ip(ip)),
            Err(_) => match whatwg_ipv4(h.trim_end_matches('.')) {
                Some(a) => TargetHost::Ip(IpAddr::V4(a)),
                None => TargetHost::Name(normalize_name(h).ok()?),
            },
        };
        Some(Target {
            scheme: None,
            host,
            port: None,
        })
    }

    /// `scheme://host:port` for messages.
    pub fn display(&self) -> String {
        format!(
            "{}://{}:{}",
            self.scheme.as_deref().unwrap_or("?"),
            self.host_display(),
            self.port.map_or_else(|| "?".into(), |p| p.to_string())
        )
    }

    /// The host alone, for messages.
    pub fn host_display(&self) -> String {
        match &self.host {
            TargetHost::Name(n) => n.clone(),
            TargetHost::Ip(IpAddr::V6(a)) => format!("[{a}]"),
            TargetHost::Ip(a) => a.to_string(),
        }
    }

    /// Is the host in a private network (literal IP or private-looking name)?
    pub fn is_private(&self) -> bool {
        match &self.host {
            TargetHost::Ip(ip) => is_private_ip(*ip),
            TargetHost::Name(n) => is_private_name(n),
        }
    }
}

/// Lowercase a host name and convert Unicode labels to punycode (IDNA).
/// A label may contain `*` (patterns); those stay as they are.
pub fn normalize_name(name: &str) -> Result<String, String> {
    let name = name.trim().trim_end_matches('.').to_lowercase();
    if name.is_empty() {
        return Err("empty host".into());
    }
    let mut out = Vec::new();
    for label in name.split('.') {
        if label.is_ascii() {
            out.push(label.to_owned());
        } else if label.contains('*') {
            return Err(format!("wildcard inside a non-ASCII label: {label:?}"));
        } else {
            match url::Host::parse(label) {
                Ok(url::Host::Domain(d)) => out.push(d),
                _ => return Err(format!("invalid host label {label:?}")),
            }
        }
    }
    Ok(out.join("."))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Matcher {
    Glob(String),
    Ip(IpAddr),
}

/// A host pattern: `[scheme://]host-glob-or-ip[:port]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEntry {
    raw: String,
    scheme: Option<String>,
    port: Option<u16>,
    matcher: Matcher,
}

impl HostEntry {
    /// Parse a pattern. `https://api.example.com` pins scheme and its default
    /// port; `api.example.com:8443` pins the port; `[::1]:8080` is an IPv6 literal.
    pub fn parse(entry: &str) -> Result<HostEntry, String> {
        let raw = entry.trim().to_owned();
        let (scheme, rest) = match raw.split_once("://") {
            Some((s, r)) => (Some(s.to_ascii_lowercase()), r),
            None => (None, raw.as_str()),
        };
        let rest = rest.split('/').next().unwrap_or(rest);
        if rest.is_empty() {
            return Err(format!("empty host pattern {entry:?}"));
        }
        if raw.contains('/') && scheme.is_none() {
            return Err(format!(
                "{entry:?}: CIDR ranges belong in allow_cidrs / deny_cidrs"
            ));
        }
        let (host, port) = if let Some(r) = rest.strip_prefix('[') {
            let (h, tail) = r
                .split_once(']')
                .ok_or_else(|| format!("bad IPv6 in {entry:?}"))?;
            let port = match tail.strip_prefix(':') {
                Some(p) => Some(
                    p.parse::<u16>()
                        .map_err(|_| format!("bad port in {entry:?}"))?,
                ),
                None if tail.is_empty() => None,
                None => return Err(format!("bad host pattern {entry:?}")),
            };
            (h.to_owned(), port)
        } else if rest.parse::<IpAddr>().is_ok() {
            (rest.to_owned(), None)
        } else {
            match rest.rsplit_once(':') {
                Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (
                    h.to_owned(),
                    Some(
                        p.parse::<u16>()
                            .map_err(|_| format!("bad port in {entry:?}"))?,
                    ),
                ),
                _ => (rest.to_owned(), None),
            }
        };
        let matcher = match host.parse::<IpAddr>() {
            Ok(ip) => Matcher::Ip(normalize_ip(ip)),
            Err(_) => Matcher::Glob(normalize_name(&host)?),
        };
        let port = port.or(match scheme.as_deref() {
            Some("https") | Some("wss") => Some(443),
            Some("http") | Some("ws") => Some(80),
            _ => None,
        });
        Ok(HostEntry {
            raw,
            scheme,
            port,
            matcher,
        })
    }

    /// The pattern as written.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    fn host_matches(&self, t: &Target) -> bool {
        match (&self.matcher, &t.host) {
            (Matcher::Glob(g), TargetHost::Name(n)) => glob_match(g, n),
            (Matcher::Ip(a), TargetHost::Ip(b)) => a == b,
            (Matcher::Glob(g), TargetHost::Ip(_)) => g == "*",
            _ => false,
        }
    }

    /// Does the pattern match `t`?
    pub fn matches(&self, t: &Target) -> bool {
        if !self.host_matches(t) {
            return false;
        }
        if let Some(s) = &self.scheme
            && t.scheme.as_deref() != Some(s.as_str())
        {
            return false;
        }
        match self.port {
            Some(p) => t.port == Some(p),
            None => true,
        }
    }

    /// Match the host only, ignoring scheme and port pins.
    pub fn matches_host_only(&self, t: &Target) -> bool {
        self.host_matches(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(u: &str) -> Target {
        Target::parse(u).unwrap()
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.example.com", "api.example.com"));
        assert!(!glob_match("*.example.com", "example.com"));
        assert!(glob_match("API.example.com", "api.EXAMPLE.com"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("a*b", "acd"));
    }

    #[test]
    fn cidr_v4_and_v6() {
        let c = Cidr::parse("10.0.0.0/8").unwrap();
        assert!(c.contains("10.255.1.1".parse().unwrap()));
        assert!(!c.contains("11.0.0.1".parse().unwrap()));
        assert!(!c.contains("fd00::1".parse().unwrap()));
        let c6 = Cidr::parse("fd00::/8").unwrap();
        assert!(c6.contains("fd12:3456::1".parse().unwrap()));
        assert!(!c6.contains("fe80::1".parse().unwrap()));
        let all = Cidr::parse("0.0.0.0/0").unwrap();
        assert!(all.contains("8.8.8.8".parse().unwrap()));
        assert!(Cidr::parse("10.0.0.0/33").is_err());
        assert!(Cidr::parse("::/129").is_err());
        assert!(Cidr::parse("nope/8").is_err());
        let one = Cidr::parse("192.0.2.7").unwrap();
        assert!(one.contains("192.0.2.7".parse().unwrap()));
        assert!(!one.contains("192.0.2.8".parse().unwrap()));
    }

    #[test]
    fn ipv4_mapped_ipv6_is_folded() {
        let c = Cidr::parse("127.0.0.0/8").unwrap();
        assert!(c.contains("::ffff:127.0.0.1".parse().unwrap()));
        assert!(is_private_ip("::ffff:10.1.2.3".parse().unwrap()));
        assert!(is_private_ip("::ffff:169.254.169.254".parse().unwrap()));
        assert!(!is_private_ip("::ffff:8.8.8.8".parse().unwrap()));
        assert!(t("http://[::ffff:7f00:1]/").is_private());
    }

    #[test]
    fn private_ranges() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "::",
            "fd00::1",
            "fe80::1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::1",
        ] {
            assert!(is_private_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700::1111",
            "64:ff9b::808:808",
        ] {
            assert!(!is_private_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn private_forms_that_parsers_normalize() {
        for u in [
            "http://2130706433/",
            "http://0x7f.1/",
            "http://017700000001/",
            "http://127.1/",
            "http://[::1]:8080/",
            "http://LOCALHOST/",
            "http://intranet/",
            "http://db.internal/",
        ] {
            assert!(t(u).is_private(), "{u}");
        }
        assert!(!t("https://api.example.com/").is_private());
    }

    #[test]
    fn entries_pin_scheme_and_port() {
        let e = HostEntry::parse("https://api.example.com").unwrap();
        assert!(e.matches(&t("https://api.example.com/x")));
        assert!(!e.matches(&t("http://api.example.com/x")));
        assert!(!e.matches(&t("https://api.example.com:8443/")));
        let e = HostEntry::parse("dev.local:8080").unwrap();
        assert!(e.matches(&t("http://dev.local:8080/")));
        assert!(e.matches(&t("https://dev.local:8080/")));
        assert!(!e.matches(&t("http://dev.local/")));
        let e = HostEntry::parse("api.example.com").unwrap();
        assert!(e.matches(&t("http://api.example.com:81/")));
    }

    #[test]
    fn ipv6_entries() {
        let e = HostEntry::parse("[::1]:8080").unwrap();
        assert!(e.matches(&t("http://[::1]:8080/")));
        assert!(!e.matches(&t("http://[::1]:9/")));
        let e = HostEntry::parse("[2001:DB8::1]").unwrap();
        assert!(e.matches(&t("https://[2001:db8:0::1]/")));
        let e = HostEntry::parse("127.0.0.1").unwrap();
        assert!(e.matches(&t("http://[::ffff:127.0.0.1]/")));
        assert!(HostEntry::parse("[::1").is_err());
    }

    #[test]
    fn idn_patterns_match_punycode_and_unicode_urls() {
        let e = HostEntry::parse("bücher.example").unwrap();
        assert!(e.matches(&t("https://bücher.example/")));
        assert!(e.matches(&t("https://xn--bcher-kva.example/")));
        assert!(e.matches(&t("https://BÜCHER.example/")));
        let w = HostEntry::parse("*.münchen.de").unwrap();
        assert!(w.matches(&t("https://api.münchen.de/")));
        assert!(!w.matches(&t("https://münchen.de.evil.com/")));
        // Homograph: Cyrillic 'а' is not Latin 'a'.
        let e = HostEntry::parse("apple.com").unwrap();
        assert!(!e.matches(&t("https://аpple.com/")));
        // Trailing-dot FQDN is the same host.
        assert!(
            HostEntry::parse("example.com")
                .unwrap()
                .matches(&t("https://example.com./"))
        );
    }

    #[test]
    fn bad_entries() {
        assert!(HostEntry::parse("").is_err());
        assert!(HostEntry::parse("10.0.0.0/8").is_err());
        assert!(HostEntry::parse("host:99999").is_err());
    }
}
