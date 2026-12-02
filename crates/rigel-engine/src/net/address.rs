//! Resolve-time address policy (the SSRF guard's DNS half).
//!
//! A URL check cannot see where a public-looking hostname really points. An
//! [`AddressFilter`] is consulted by the client's resolver with every address
//! a name resolves to; refused addresses are dropped and, if none is left,
//! the connection fails. The connector then connects to exactly the addresses
//! the resolver returned, so the address that was checked is the address that
//! is used (no second lookup, hence no DNS rebinding window). IP-literal URLs
//! never reach the resolver, so the client checks those itself.
//!
//! Limitation: through an HTTP/SOCKS proxy the proxy resolves the target, so
//! the filter then only sees the proxy's own address.

use std::net::IpAddr;
use std::sync::Arc;

/// Decides whether a connection to a resolved address may be made.
pub trait AddressFilter: Send + Sync + std::fmt::Debug {
    /// Allow (`Ok`) or refuse (`Err(reason)`) connecting to `ip`, reached via `host`.
    fn check(&self, host: &str, ip: IpAddr) -> Result<(), String>;
}

/// Static name-to-address table consulted before DNS (like `curl --resolve`).
pub type HostOverride = Arc<dyn Fn(&str) -> Option<Vec<IpAddr>> + Send + Sync>;

/// Refuses loopback, private, link-local and other non-public addresses.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyPrivateAddresses;

impl AddressFilter for DenyPrivateAddresses {
    fn check(&self, host: &str, ip: IpAddr) -> Result<(), String> {
        if is_non_public(ip) {
            Err(format!("{host} resolves to non-public address {ip}"))
        } else {
            Ok(())
        }
    }
}

/// Loopback, RFC 1918, link-local, CGNAT, unique-local, unspecified and
/// documentation-adjacent ranges, including IPv4 embedded in IPv6.
pub fn is_non_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_loopback()
                || a.is_private()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
        }
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return is_non_public(IpAddr::V4(v4));
            }
            let s = a.segments();
            s[..6].iter().all(|x| *x == 0)
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xffc0) == 0xfec0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_addresses() {
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "169.254.169.254",
            "192.168.0.1",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_non_public(bad.parse().unwrap()), "{bad}");
        }
        for good in ["93.184.216.34", "8.8.8.8", "2606:4700::1111"] {
            assert!(!is_non_public(good.parse().unwrap()), "{good}");
        }
    }
}
