//! DNS TXT lookups behind a trait, so domain verification needs no network in tests.

use std::future::Future;
use std::pin::Pin;

/// Boxed future returned by [`DnsResolver::txt_records`].
pub type DnsFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send + 'a>>;

/// Looks up the TXT records of a DNS name.
pub trait DnsResolver: Send + Sync {
    /// All TXT strings published at `name` (each record's chunks concatenated).
    fn txt_records<'a>(&'a self, name: &'a str) -> DnsFuture<'a>;
}

/// Placeholder resolver that always fails: no DNS library is wired in yet, so domain
/// verification (and therefore JIT provisioning) is unavailable until one is supplied.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnconfiguredResolver;

impl DnsResolver for UnconfiguredResolver {
    fn txt_records<'a>(&'a self, _name: &'a str) -> DnsFuture<'a> {
        Box::pin(async { Err("no DNS resolver is configured on this server".to_string()) })
    }
}

/// DNS name that must carry the TXT challenge for `domain`.
pub fn challenge_name(domain: &str) -> String {
    format!("_rigel-challenge.{domain}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_name_is_prefixed() {
        assert_eq!(challenge_name("a.com"), "_rigel-challenge.a.com");
    }
}
