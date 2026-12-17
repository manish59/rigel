//! Safety checks for load tests: never aim load at a host the user has not
//! explicitly approved.
//!
//! Local hosts (`localhost`, loopback, private and link-local addresses) are
//! allowed. Anything else needs `--yes` / the desktop confirmation, or an entry
//! in the profile's `allow_hosts`. The check runs before the test (on the
//! hosts the target's URLs resolve to) and again on every send through
//! [`HostGate`], so a URL a script builds at run time is covered too.

use std::net::IpAddr;
use std::sync::Arc;

use rigel_model::{Collection, load::LoadProfile};
use rigel_script::VariableScopes;

use super::matches_target;
use crate::net::{host_matches, is_non_public};
use crate::single::SendGuard;

/// Is `host` a name or address that is local to this machine or network?
pub fn is_local_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    h.parse::<IpAddr>().is_ok_and(is_non_public)
}

/// Host and port of `url`, if it parses.
pub fn host_port(url: &str) -> Option<(String, Option<u16>)> {
    let u = url::Url::parse(url).ok()?;
    Some((u.host_str()?.to_owned(), u.port_or_known_default()))
}

/// Hosts the target's request URLs point at, with `{{variables}}` filled from
/// `scopes`. A URL whose host is still unresolved is reported as written.
pub fn target_hosts(
    collection: &Collection,
    profile: &LoadProfile,
    scopes: &VariableScopes,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (anc, item) in collection.flatten() {
        if !matches_target(&profile.target.path, &anc, item) {
            continue;
        }
        if !item.request.kind.is_http() {
            continue;
        }
        let url = crate::vars::interpolate(&item.request.url, scopes);
        let host = host_port(&url)
            .map(|(h, p)| match p {
                Some(p) => format!("{h}:{p}"),
                None => h,
            })
            .unwrap_or_else(|| url.clone());
        if !out.contains(&host) {
            out.push(host);
        }
    }
    out
}

fn bare(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    }
}

/// Hosts among `hosts` that need confirmation: not local and not allow-listed.
pub fn needs_confirmation(profile: &LoadProfile, hosts: &[String]) -> Vec<String> {
    hosts
        .iter()
        .filter(|h| !is_local_host(bare(h)))
        .filter(|h| !allowed(&profile.allow_hosts, h))
        .cloned()
        .collect()
}

fn allowed(allow: &[String], host_with_port: &str) -> bool {
    let (host, port) = match host_with_port.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h, p.parse::<u16>().ok()),
        _ => (host_with_port, None),
    };
    allow.iter().any(|p| host_matches(p, host, port))
}

/// A [`SendGuard`] that refuses sends to non-local hosts that are neither
/// allow-listed nor confirmed, then defers to the workspace policy guard.
#[derive(Debug)]
pub struct HostGate {
    allow: Vec<String>,
    confirmed: bool,
    inner: Option<Arc<dyn SendGuard>>,
}

impl HostGate {
    /// Gate for `profile`; `confirmed` is `--yes` or the dialog answer.
    pub fn new(profile: &LoadProfile, confirmed: bool, inner: Option<Arc<dyn SendGuard>>) -> Self {
        Self {
            allow: profile.allow_hosts.clone(),
            confirmed,
            inner,
        }
    }
}

impl HostGate {
    /// Refuse `url` when it is not local, not listed and not confirmed.
    fn gate(&self, url: &str) -> Result<(), String> {
        if !self.confirmed
            && let Some((host, port)) = host_port(url)
            && !is_local_host(&host)
            && !self.allow.iter().any(|p| host_matches(p, &host, port))
        {
            return Err(format!(
                "load test refused: {host} is not a local host (confirm with --yes or add it to allow_hosts)"
            ));
        }
        Ok(())
    }
}

impl SendGuard for HostGate {
    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        self.gate(url)?;
        match &self.inner {
            Some(g) => g.check(method, url),
            None => Ok(()),
        }
    }

    fn check_request(
        &self,
        method: &str,
        url: &str,
        headers: &[rigel_script::Header],
        body: Option<&[u8]>,
    ) -> Result<(), String> {
        self.gate(url)?;
        match &self.inner {
            Some(g) => g.check_request(method, url, headers, body),
            None => Ok(()),
        }
    }

    fn check_op(&self, op: &str, target: &str) -> Result<(), String> {
        self.gate(target)?;
        match &self.inner {
            Some(g) => g.check_op(op, target),
            None => Ok(()),
        }
    }

    fn check_token(&self, url: &str) -> Result<(), String> {
        self.gate(url)?;
        match &self.inner {
            Some(g) => g.check_token(url),
            None => Ok(()),
        }
    }

    fn address_filter(&self, method: &str) -> Option<Arc<dyn crate::net::AddressFilter>> {
        self.inner.as_ref().and_then(|g| g.address_filter(method))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_detection() {
        for h in [
            "localhost",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.9",
            "::1",
            "[::1]",
            "api.localhost",
        ] {
            assert!(is_local_host(h), "{h}");
        }
        for h in ["example.com", "8.8.8.8", "api.staging.internal.example"] {
            assert!(!is_local_host(h), "{h}");
        }
    }

    #[test]
    fn confirmation_and_allow_list() {
        let mut p = LoadProfile::named("x");
        let hosts = vec![
            "127.0.0.1:8080".to_owned(),
            "api.example.com:443".to_owned(),
        ];
        assert_eq!(needs_confirmation(&p, &hosts), vec!["api.example.com:443"]);
        p.allow_hosts = vec!["*.example.com".into()];
        assert!(needs_confirmation(&p, &hosts).is_empty());
    }

    #[test]
    fn allow_hosts_forms() {
        let hosts = vec!["gateway:80".to_owned(), "other:80".to_owned()];
        let mut p = LoadProfile::named("x");
        for (allow, left) in [
            (vec!["gateway"], vec!["other:80"]),
            (vec!["gateway:80"], vec!["other:80"]),
            (vec!["gateway:8080"], vec!["gateway:80", "other:80"]),
            (vec!["gateway", "other:80"], vec![]),
        ] {
            p.allow_hosts = allow.into_iter().map(String::from).collect();
            assert_eq!(needs_confirmation(&p, &hosts), left, "{:?}", p.allow_hosts);
        }
        let g = vec![
            "a.staging.example.com:443".to_owned(),
            "example.com:443".to_owned(),
        ];
        p.allow_hosts = vec!["*.staging.example.com".into()];
        assert_eq!(needs_confirmation(&p, &g), vec!["example.com:443"]);
    }

    #[test]
    fn gate_refuses_until_confirmed() {
        let p = LoadProfile::named("x");
        let gate = HostGate::new(&p, false, None);
        assert!(gate.check("GET", "http://127.0.0.1:1/x").is_ok());
        assert!(gate.check("GET", "https://api.example.com/x").is_err());
        let yes = HostGate::new(&p, true, None);
        assert!(yes.check("GET", "https://api.example.com/x").is_ok());
    }
}
