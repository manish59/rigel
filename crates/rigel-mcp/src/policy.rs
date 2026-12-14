//! Agent guardrails: `agent-policy.toml` in the collection (`.rigel/`) and in
//! the user config dir. Multiple files combine restrictively.
//!
//! The file format is unchanged; each file is translated into `rigel-policy`
//! rules and every decision is made there (see `docs/policy.md`).

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use rigel_policy::{HostEntry, Level, RuleSpec, SendContext, Target};
use serde::Deserialize;

pub use rigel_policy::glob_match;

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
    rules: rigel_policy::Policy,
    /// One allow-list per file, kept for the origin queries below.
    host_lists: Vec<Vec<HostEntry>>,
    files: usize,
    /// Smallest `max_response_bytes` across files.
    pub max_response_bytes: Option<usize>,
    /// Smallest rate limit across files.
    pub rate_limit_per_minute: Option<u32>,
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

    fn target(&self) -> Option<Target> {
        let mut t = Target::from_host(&self.host)?;
        t.scheme = self.scheme.clone();
        t.port = self.port;
        Some(t)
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

fn merge_min<T: Ord + Copy>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The agent policy files for collection `root`, in load order: the collection's
/// `.rigel/agent-policy.toml`, the project's (next to its governance `policy.toml`,
/// RIGEL-AUDIT-048) for both the project the server was started on and the one found above
/// `root` (a collection cannot hide the first by holding its own project marker), and the
/// user-level file. They combine restrictively.
pub fn policy_paths(
    root: &Path,
    project_root: Option<&Path>,
    user: Option<&Path>,
) -> Vec<std::path::PathBuf> {
    let mut paths = vec![root.join(".rigel/agent-policy.toml")];
    let projects = [
        project_root.map(Path::to_path_buf),
        rigel_model::project::find_project(root),
    ];
    for project in projects.into_iter().flatten() {
        let p = project.join(".rigel/agent-policy.toml");
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths.extend(user.map(Path::to_path_buf));
    paths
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
            eff.add(p)
                .map_err(|e| format!("invalid policy {}: {e}", path.display()))?;
            eff.sources.push(path.display().to_string());
        }
        Ok(eff)
    }

    /// Combine one more policy (always more restrictive, never less).
    pub fn add(&mut self, p: Policy) -> Result<(), String> {
        let n = self.files;
        let mut specs = Vec::new();
        let spec = |id: String| RuleSpec {
            id,
            ..RuleSpec::default()
        };
        for (i, (env, methods)) in p.denied_methods.iter().enumerate() {
            if methods.is_empty() {
                continue;
            }
            specs.push(RuleSpec {
                envs: vec![env.clone()],
                deny_methods: methods.clone(),
                description: Some(format!("denied_methods.{env}")),
                ..spec(format!("f{n}.denied_methods.{i}"))
            });
        }
        for (i, (host, methods)) in p.denied_methods_by_host.iter().enumerate() {
            if methods.is_empty() {
                continue;
            }
            specs.push(RuleSpec {
                hosts: vec![host.clone()],
                deny_methods: methods.clone(),
                description: Some(format!("denied_methods_by_host.{host}")),
                ..spec(format!("f{n}.denied_methods_by_host.{i}"))
            });
        }
        let allow = if p.allowed_hosts.is_empty() {
            None
        } else {
            let list = p
                .allowed_hosts
                .iter()
                .map(|h| HostEntry::parse(h))
                .collect::<Result<Vec<_>, _>>()?;
            specs.push(RuleSpec {
                allow_hosts: Some(p.allowed_hosts.clone()),
                description: Some("allowed_hosts".into()),
                ..spec(format!("f{n}.allowed_hosts"))
            });
            Some(list)
        };
        for (i, c) in p.confirm.iter().enumerate() {
            specs.push(RuleSpec {
                envs: c.envs.clone(),
                methods: c.methods.clone(),
                hosts: c.hosts.clone(),
                confirm: true,
                description: Some("confirm".into()),
                ..spec(format!("f{n}.confirm.{i}"))
            });
        }
        let compiled =
            rigel_policy::Policy::from_rules(Level::Local, &specs).map_err(|e| e.to_string())?;
        self.rules.merge_in(compiled);
        self.host_lists.extend(allow);
        self.files += 1;
        self.max_response_bytes = merge_min(self.max_response_bytes, p.max_response_bytes);
        self.rate_limit_per_minute = merge_min(self.rate_limit_per_minute, p.rate_limit_per_minute);
        Ok(())
    }

    /// True if any host restriction is configured.
    pub fn restricts_hosts(&self) -> bool {
        !self.host_lists.is_empty()
    }

    /// True if the policy has any rule an agent-controlled script could
    /// sidestep by changing the request (hosts, methods, confirmations).
    pub fn is_restrictive(&self) -> bool {
        !self.rules.rules().is_empty()
    }

    /// Is `origin` allowed by every allow-list?
    pub fn origin_allowed(&self, o: &Origin) -> bool {
        let Some(t) = o.target() else {
            return self.host_lists.is_empty();
        };
        self.host_lists
            .iter()
            .all(|list| list.iter().any(|e| e.matches(&t)))
    }

    /// Is `host` (ignoring scheme and port) allowed by every allow-list?
    pub fn host_allowed(&self, host: &str) -> bool {
        let Some(t) = Target::from_host(host) else {
            return self.host_lists.is_empty();
        };
        self.host_lists
            .iter()
            .all(|list| list.iter().any(|e| e.matches_host_only(&t)))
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
        let mut ctx =
            SendContext::for_host(method, None).with_target(origin.and_then(Origin::target));
        ctx.environment = env;
        match self.rules.evaluate_send(&ctx) {
            rigel_policy::Decision::Allow => Decision::Allow,
            rigel_policy::Decision::Deny(r) => Decision::Deny(r.to_string()),
            rigel_policy::Decision::Confirm(_) => Decision::Confirm(format!(
                "Agent wants to send {} to {} (environment {})",
                method.to_uppercase(),
                origin.map_or("(unknown host)", |o| o.host.as_str()),
                env.unwrap_or("none")
            )),
        }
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
        e.add(toml::from_str(text).unwrap()).unwrap();
        e
    }

    /// RIGEL-AUDIT-048: a policy next to the project's governance file applies to every
    /// collection in the project, combined with the collection's own.
    #[test]
    fn project_level_agent_policy_applies() {
        let d = tempfile::tempdir().unwrap();
        rigel_model::project::create_project(d.path(), "P").unwrap();
        let coll = d.path().join("collections/orders");
        std::fs::create_dir_all(coll.join(".rigel")).unwrap();
        std::fs::create_dir_all(d.path().join(".rigel")).unwrap();
        std::fs::write(
            d.path().join(".rigel/agent-policy.toml"),
            "[denied_methods]\n\"*\" = [\"POST\"]\n",
        )
        .unwrap();
        std::fs::write(
            coll.join(".rigel/agent-policy.toml"),
            "[denied_methods]\n\"*\" = [\"DELETE\"]\n",
        )
        .unwrap();
        let paths = policy_paths(&coll, None, None);
        let refs: Vec<&Path> = paths.iter().map(std::path::PathBuf::as_path).collect();
        let p = EffectivePolicy::load(&refs).unwrap();
        assert_eq!(p.sources.len(), 2, "{:?}", p.sources);
        for m in ["POST", "DELETE"] {
            assert!(
                !matches!(p.decide(None, m, Some("api.example")), Decision::Allow),
                "{m}"
            );
        }
        assert!(matches!(
            p.decide(None, "GET", Some("api.example")),
            Decision::Allow
        ));
        // A collection holding its own project marker cannot hide the server's project.
        std::fs::write(coll.join("rigel-project.toml"), "name = \"inner\"\n").unwrap();
        let paths = policy_paths(&coll, Some(d.path()), None);
        assert!(
            paths.contains(&d.path().join(".rigel/agent-policy.toml")),
            "{paths:?}"
        );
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
    fn denial_text_names_method_and_rule() {
        let p = policy("[denied_methods]\nprod = [\"DELETE\"]\n");
        let Decision::Deny(r) = p.decide(Some("prod"), "DELETE", Some("x")) else {
            panic!()
        };
        assert!(r.starts_with("method DELETE is denied"), "{r}");
        assert!(r.contains("[rule local/f0.denied_methods.0]"), "{r}");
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
        )
        .unwrap();
        assert!(p.host_allowed("api.example.com"));
        assert!(!p.host_allowed("www.example.com"));
        assert_eq!(p.max_response_bytes, Some(100));
        assert!(matches!(
            p.decide(None, "GET", Some("www.example.com")),
            Decision::Deny(_)
        ));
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

    #[test]
    fn invalid_entries_fail_closed() {
        let mut e = EffectivePolicy::default();
        assert!(
            e.add(toml::from_str("allowed_hosts = [\"10.0.0.0/8\"]").unwrap())
                .is_err()
        );
    }
}
