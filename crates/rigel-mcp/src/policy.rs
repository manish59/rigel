//! Agent guardrails: `agent-policy.toml` in the collection (`.rigel/`) and in
//! the user config dir. Multiple files combine restrictively.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Deserialize;

/// A `[[confirm]]` rule: matching requests need a human's approval.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmRule {
    /// Environment names (case-insensitive, `*` = any). Empty = any.
    #[serde(default)]
    pub envs: Vec<String>,
    /// Methods (case-insensitive). Empty = any.
    #[serde(default)]
    pub methods: Vec<String>,
    /// Host globs. Empty = any.
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// One policy file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Host globs (`api.example.com`, `*.internal.dev`). Empty = any host.
    /// An entry may pin the scheme and port: `https://api.example.com`
    /// (default port of the scheme), `api.example.com:8443`.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Methods refused per environment name (`*` = every environment).
    /// The environment name is chosen by the agent; prefer
    /// `denied_methods_by_host` for anything that must hold.
    #[serde(default)]
    pub denied_methods: BTreeMap<String, Vec<String>>,
    /// Methods refused per host glob, whatever environment is named.
    #[serde(default)]
    pub denied_methods_by_host: BTreeMap<String, Vec<String>>,
    /// Cap on bytes of response content returned to the model per call.
    #[serde(default)]
    pub max_response_bytes: Option<usize>,
    /// Requests per minute across all agent calls.
    #[serde(default)]
    pub rate_limit_per_minute: Option<u32>,
    /// Rules that require human confirmation (MCP elicitation).
    #[serde(default)]
    pub confirm: Vec<ConfirmRule>,
}

/// The combined effect of every policy file that applies.
#[derive(Debug, Clone, Default)]
pub struct EffectivePolicy {
    host_lists: Vec<Vec<String>>,
    denied: Vec<(String, Vec<String>)>,
    denied_by_host: Vec<(String, Vec<String>)>,
    /// Smallest `max_response_bytes` across files.
    pub max_response_bytes: Option<usize>,
    /// Smallest rate limit across files.
    pub rate_limit_per_minute: Option<u32>,
    confirm: Vec<ConfirmRule>,
    /// Files that were loaded, for display.
    pub sources: Vec<String>,
}

/// Where a request goes: scheme, host and port, as far as known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Origin {
    /// Lowercase scheme (`http`, `https`).
    pub scheme: Option<String>,
    /// Host name or IP.
    pub host: String,
    /// Port, including the scheme default.
    pub port: Option<u16>,
}

impl Origin {
    /// Origin of an absolute URL (`None` if it has no host).
    pub fn of_url(url: &str) -> Option<Origin> {
        let u = url::Url::parse(url).ok()?;
        Some(Origin {
            scheme: Some(u.scheme().to_owned()),
            host: u.host_str()?.to_owned(),
            port: u.port_or_known_default(),
        })
    }

    /// Same scheme, host and port.
    pub fn same_origin(&self, other: &Origin) -> bool {
        self.scheme == other.scheme
            && self.port == other.port
            && self.host.eq_ignore_ascii_case(&other.host)
    }
}

/// One `allowed_hosts` entry: `[scheme://]host-glob[:port]`.
fn entry_matches(entry: &str, o: &Origin) -> bool {
    let (scheme, rest) = match entry.split_once("://") {
        Some((s, r)) => (Some(s.to_ascii_lowercase()), r),
        None => (None, entry),
    };
    let rest = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            (h, p.parse::<u16>().ok())
        }
        _ => (rest, None),
    };
    if !glob_match(host, &o.host) {
        return false;
    }
    if let Some(s) = &scheme
        && o.scheme.as_deref() != Some(s.as_str())
    {
        return false;
    }
    let default_port = match scheme.as_deref() {
        Some("https") => Some(443),
        Some("http") => Some(80),
        _ => None,
    };
    let want_port = port.or(default_port);
    match want_port {
        Some(p) => o.port == Some(p),
        None => true,
    }
}

/// What the policy says about one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Go ahead.
    Allow,
    /// Refused, with the reason shown to the agent.
    Deny(String),
    /// Needs a human; the string is the prompt.
    Confirm(String),
}

impl Decision {
    /// Short label for the audit log.
    pub fn label(&self) -> String {
        match self {
            Decision::Allow => "allow".into(),
            Decision::Deny(r) => format!("deny: {r}"),
            Decision::Confirm(_) => "confirm".into(),
        }
    }
}

/// Glob match with `*` (any run of characters), case-insensitive.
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

impl EffectivePolicy {
    /// Load and combine the given policy files. A missing file is fine; an
    /// unreadable or invalid one is an error (callers fail closed).
    pub fn load(paths: &[&Path]) -> Result<Self, String> {
        let mut eff = EffectivePolicy::default();
        for path in paths {
            let text = match std::fs::read_to_string(path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
            };
            let p: Policy = toml::from_str(&text)
                .map_err(|e| format!("invalid policy {}: {e}", path.display()))?;
            eff.add(p);
            eff.sources.push(path.display().to_string());
        }
        Ok(eff)
    }

    /// Combine one more policy (always more restrictive, never less).
    pub fn add(&mut self, p: Policy) {
        if !p.allowed_hosts.is_empty() {
            self.host_lists.push(p.allowed_hosts);
        }
        for (host, methods) in p.denied_methods_by_host {
            self.denied_by_host
                .push((host, methods.iter().map(|m| m.to_uppercase()).collect()));
        }
        for (env, methods) in p.denied_methods {
            self.denied.push((
                env.to_lowercase(),
                methods.iter().map(|m| m.to_uppercase()).collect(),
            ));
        }
        self.max_response_bytes = match (self.max_response_bytes, p.max_response_bytes) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.rate_limit_per_minute = match (self.rate_limit_per_minute, p.rate_limit_per_minute) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.confirm.extend(p.confirm);
    }

    /// True if any host restriction is configured.
    pub fn restricts_hosts(&self) -> bool {
        !self.host_lists.is_empty()
    }

    /// True if the policy has any rule an agent-controlled script could
    /// sidestep by changing the request (hosts, methods, confirmations).
    pub fn is_restrictive(&self) -> bool {
        self.restricts_hosts()
            || !self.denied.is_empty()
            || !self.denied_by_host.is_empty()
            || !self.confirm.is_empty()
    }

    /// Is `origin` allowed by every allow-list?
    pub fn origin_allowed(&self, o: &Origin) -> bool {
        self.host_lists
            .iter()
            .all(|list| list.iter().any(|g| entry_matches(g, o)))
    }

    /// Is `host` (ignoring scheme and port) allowed by every allow-list?
    pub fn host_allowed(&self, host: &str) -> bool {
        self.host_lists.iter().all(|list| {
            list.iter().any(|g| {
                let h = g.split_once("://").map_or(g.as_str(), |(_, r)| r);
                let h = h.split(['/', ':']).next().unwrap_or(h);
                glob_match(h, host)
            })
        })
    }

    fn denies(&self, env: Option<&str>, method: &str, host: Option<&str>) -> bool {
        let env = env.unwrap_or("").to_lowercase();
        let method = method.to_uppercase();
        self.denied.iter().any(|(e, methods)| {
            (e == "*" || (!env.is_empty() && *e == env)) && methods.contains(&method)
        }) || self
            .denied_by_host
            .iter()
            .any(|(g, methods)| methods.contains(&method) && host.is_none_or(|h| glob_match(g, h)))
    }

    /// Decide one request to `url`. An unparsable URL has no known origin.
    pub fn decide_url(&self, env: Option<&str>, method: &str, url: &str) -> Decision {
        self.decide_origin(env, method, Origin::of_url(url).as_ref())
    }

    /// Decide one request. `host` is `None` when it cannot be determined.
    pub fn decide(&self, env: Option<&str>, method: &str, host: Option<&str>) -> Decision {
        let o = host.map(|h| Origin {
            scheme: None,
            host: h.to_owned(),
            port: None,
        });
        self.decide_origin(env, method, o.as_ref())
    }

    /// Decide one request; `origin` is `None` when it cannot be determined.
    pub fn decide_origin(
        &self,
        env: Option<&str>,
        method: &str,
        origin: Option<&Origin>,
    ) -> Decision {
        let host = origin.map(|o| o.host.as_str());
        if self.denies(env, method, host) {
            return Decision::Deny(format!(
                "method {} is denied in environment {:?} by agent policy",
                method.to_uppercase(),
                env.unwrap_or("(none)")
            ));
        }
        if self.restricts_hosts() {
            match origin {
                None => {
                    return Decision::Deny(
                        "request host could not be determined and an allowed_hosts policy is set"
                            .into(),
                    );
                }
                Some(o) if !self.origin_allowed(o) => {
                    return Decision::Deny(format!(
                        "{}://{}:{} is not in allowed_hosts",
                        o.scheme.as_deref().unwrap_or("?"),
                        o.host,
                        o.port.map_or_else(|| "?".into(), |p| p.to_string())
                    ));
                }
                Some(_) => {}
            }
        }
        let env_l = env.unwrap_or("").to_lowercase();
        for r in &self.confirm {
            let env_ok =
                r.envs.is_empty() || r.envs.iter().any(|e| e == "*" || e.to_lowercase() == env_l);
            let method_ok =
                r.methods.is_empty() || r.methods.iter().any(|m| m.eq_ignore_ascii_case(method));
            let host_ok = r.hosts.is_empty()
                || host.is_some_and(|h| r.hosts.iter().any(|g| glob_match(g, h)));
            if env_ok && method_ok && host_ok {
                return Decision::Confirm(format!(
                    "Agent wants to send {} to {} (environment {})",
                    method.to_uppercase(),
                    host.unwrap_or("(unknown host)"),
                    env.unwrap_or("none")
                ));
            }
        }
        Decision::Allow
    }
}

/// Methods that mutate remote state.
pub fn is_mutating(method: &str) -> bool {
    !matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS"
    )
}

/// Advisory for the permissive default: which methods a sensible policy
/// would block for a production-looking environment.
pub fn default_advisory(env: Option<&str>, method: &str) -> Option<String> {
    let env = env?;
    let l = env.to_lowercase();
    let prod = ["prod", "production", "live"].iter().any(|p| l.contains(p));
    (prod && is_mutating(method)).then(|| {
        format!(
            "no policy blocks {} in {env:?}; a recommended policy would (denied_methods.{env} = [\"POST\",\"PUT\",\"PATCH\",\"DELETE\"])",
            method.to_uppercase()
        )
    })
}

/// Sliding-window rate limiter.
#[derive(Debug, Default)]
pub struct RateLimiter {
    hits: VecDeque<Instant>,
}

impl RateLimiter {
    /// Try to take `n` slots under `limit` per minute. `Err` carries the
    /// seconds until a slot frees up.
    pub fn take(&mut self, limit: u32, n: usize) -> Result<(), u64> {
        let now = Instant::now();
        let window = Duration::from_secs(60);
        while self
            .hits
            .front()
            .is_some_and(|t| now.duration_since(*t) >= window)
        {
            self.hits.pop_front();
        }
        if self.hits.len() + n > limit as usize {
            let wait = self.hits.front().map_or(60, |t| {
                window.saturating_sub(now.duration_since(*t)).as_secs() + 1
            });
            return Err(wait);
        }
        for _ in 0..n {
            self.hits.push_back(now);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(text: &str) -> EffectivePolicy {
        let mut e = EffectivePolicy::default();
        e.add(toml::from_str(text).unwrap());
        e
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.example.com", "api.example.com"));
        assert!(!glob_match("*.example.com", "example.com"));
        assert!(glob_match("API.example.com", "api.EXAMPLE.com"));
        assert!(glob_match("*", "anything"));
        assert!(!glob_match("a*b", "acd"));
    }

    #[test]
    fn denied_methods_per_env() {
        let p = policy("[denied_methods]\nprod = [\"delete\", \"POST\"]\n");
        assert!(matches!(
            p.decide(Some("Prod"), "DELETE", Some("x")),
            Decision::Deny(_)
        ));
        assert_eq!(p.decide(Some("dev"), "DELETE", Some("x")), Decision::Allow);
        assert_eq!(p.decide(Some("prod"), "GET", Some("x")), Decision::Allow);
    }

    #[test]
    fn host_allowlist_fails_closed() {
        let p = policy("allowed_hosts = [\"api.example.com\"]");
        assert_eq!(
            p.decide(None, "GET", Some("api.example.com")),
            Decision::Allow
        );
        assert!(matches!(
            p.decide(None, "GET", Some("evil.com")),
            Decision::Deny(_)
        ));
        assert!(matches!(p.decide(None, "GET", None), Decision::Deny(_)));
    }

    #[test]
    fn files_combine_restrictively() {
        let mut p = policy("allowed_hosts = [\"*.example.com\"]\nmax_response_bytes = 5000");
        p.add(
            toml::from_str("allowed_hosts = [\"api.example.com\"]\nmax_response_bytes = 100")
                .unwrap(),
        );
        assert!(p.host_allowed("api.example.com"));
        assert!(!p.host_allowed("www.example.com"));
        assert_eq!(p.max_response_bytes, Some(100));
    }

    #[test]
    fn confirm_rules() {
        let p = policy("[[confirm]]\nenvs = [\"prod\"]\nmethods = [\"POST\"]\n");
        assert!(matches!(
            p.decide(Some("prod"), "post", Some("h")),
            Decision::Confirm(_)
        ));
        assert_eq!(p.decide(Some("prod"), "GET", Some("h")), Decision::Allow);
    }

    #[test]
    fn allowlist_entries_can_pin_scheme_and_port() {
        let p = policy("allowed_hosts = [\"https://api.example.com\", \"dev.local:8080\"]");
        let d = |u: &str| p.decide_url(None, "GET", u);
        assert_eq!(d("https://api.example.com/x"), Decision::Allow);
        assert_eq!(d("https://api.example.com:443/x"), Decision::Allow);
        assert!(matches!(d("http://api.example.com/x"), Decision::Deny(_)));
        assert!(matches!(
            d("https://api.example.com:8443/"),
            Decision::Deny(_)
        ));
        assert_eq!(d("http://dev.local:8080/"), Decision::Allow);
        assert_eq!(d("https://dev.local:8080/"), Decision::Allow);
        assert!(matches!(d("http://dev.local/"), Decision::Deny(_)));
        // Host-only entries keep matching any scheme and port.
        let p = policy("allowed_hosts = [\"api.example.com\"]");
        assert_eq!(
            p.decide_url(None, "GET", "http://api.example.com:81/"),
            Decision::Allow
        );
    }

    #[test]
    fn denied_methods_by_host_ignores_environment_name() {
        let p = policy("[denied_methods_by_host]\n\"*.prod.example.com\" = [\"delete\"]\n");
        assert!(matches!(
            p.decide(
                Some("totally-not-prod"),
                "DELETE",
                Some("api.prod.example.com")
            ),
            Decision::Deny(_)
        ));
        assert_eq!(
            p.decide(None, "DELETE", Some("api.dev.example.com")),
            Decision::Allow
        );
        // Unknown host: fail closed for a listed method.
        assert!(matches!(p.decide(None, "DELETE", None), Decision::Deny(_)));
    }

    #[test]
    fn rate_limit_window() {
        let mut r = RateLimiter::default();
        assert!(r.take(2, 1).is_ok());
        assert!(r.take(2, 1).is_ok());
        assert!(r.take(2, 1).is_err());
    }

    #[test]
    fn advisory_in_permissive_default() {
        assert!(default_advisory(Some("production"), "DELETE").is_some());
        assert!(default_advisory(Some("dev"), "DELETE").is_none());
        assert!(default_advisory(Some("production"), "GET").is_none());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<Policy>("alowed_hosts = []").is_err());
    }
}
