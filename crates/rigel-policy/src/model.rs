//! The policy model: the TOML file, its validation, and merging levels.

use serde::{Deserialize, Serialize};

use crate::matching::{Cidr, HostEntry, glob_match};

/// Policy file format version understood by this build.
pub const POLICY_VERSION: u32 = 1;

/// Where a policy comes from. Higher levels (earlier) win: a lower level can
/// only restrict further, never loosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Organisation-wide.
    Org,
    /// A team.
    Team,
    /// A workspace.
    Workspace,
    /// This machine or collection.
    Local,
}

impl Level {
    /// Lowercase name, as used in rule ids.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Org => "org",
            Level::Team => "team",
            Level::Workspace => "workspace",
            Level::Local => "local",
        }
    }
}

/// Why a policy could not be loaded.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PolicyError {
    /// The TOML is malformed or has unknown keys.
    #[error("invalid policy: {0}")]
    Parse(String),
    /// `version` is missing or not supported.
    #[error("unsupported policy version {0} (this build understands version 1)")]
    Version(u32),
    /// A rule or setting is invalid.
    #[error("invalid policy: {0}")]
    Invalid(String),
}

/// One `[[rule]]` as written in the file. Scope fields (`envs`, `collections`,
/// `hosts`, `methods`) pick the requests a rule applies to; every other field
/// is a restriction. A rule can only restrict: there is no allow-override.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleSpec {
    /// Rule id shown in decisions and audit entries (unique within the file).
    pub id: String,
    /// Free-text note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Scope: environment name globs (case-insensitive). Empty = any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub envs: Vec<String>,
    /// Scope: collection name globs. Empty = any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collections: Vec<String>,
    /// Scope: host patterns (`[scheme://]host-glob[:port]`). Empty = any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    /// Scope: methods. Empty = any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,

    /// Only these host patterns may be called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_hosts: Option<Vec<String>>,
    /// Only these IP ranges may be called (union with `allow_hosts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_cidrs: Option<Vec<String>>,
    /// These host patterns may not be called.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_hosts: Vec<String>,
    /// These IP ranges may not be called.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_cidrs: Vec<String>,
    /// Refuse loopback, RFC 1918, link-local, CGNAT, unique-local and
    /// private-looking names.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_private_networks: bool,
    /// Only these methods are allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_methods: Option<Vec<String>>,
    /// These methods are refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_methods: Vec<String>,
    /// Shorthand for `allow_methods = ["GET", "HEAD", "OPTIONS"]`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    /// Require `https` (or `wss`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_tls: bool,
    /// Longest request timeout allowed, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_timeout_ms: Option<u64>,
    /// Largest response body allowed, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_response_bytes: Option<u64>,
    /// Refuse requests with `verify_tls = false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub forbid_insecure_tls: bool,
    /// Refuse requests that set their own proxy.
    #[serde(default, skip_serializing_if = "is_false")]
    pub forbid_request_proxy: bool,
    /// Secrets may not be exported or printed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub forbid_secret_export: bool,
    /// Matching sends need a human's confirmation.
    #[serde(default, skip_serializing_if = "is_false")]
    pub confirm: bool,
    /// Matching requests must carry authentication.
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_auth: bool,
    /// Obligation: responses must be validated against the OpenAPI spec.
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_openapi_validation: bool,
    /// Obligation: a breaking-change check must pass before a run.
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_breaking_change_gate: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// `[execution]`: where runs may happen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionSpec {
    /// Allowed locations: `local`, `runner:<label>` (globs allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
}

/// `[plugins]`: which plugins may load.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginsSpec {
    /// Only plugin ids matching these globs may load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    /// Plugin ids matching these globs never load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
}

/// `[discovery]`: whether `.rigel/policy.toml` inside a collection is read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverySpec {
    /// `true` lets the collection's own policy file apply (it can only
    /// restrict); `false` forbids it. `false` anywhere wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_policy: Option<bool>,
}

/// One `[[read_requests]]` entry: POSTs (or other methods) to these hosts and paths count as
/// reads under a `read_only` rule of the same or a lower level (ADR 0047).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequestSpec {
    /// Entry id shown in decisions and audit entries (unique within the file).
    pub id: String,
    /// Free-text note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Methods the entry covers (required).
    #[serde(default)]
    pub methods: Vec<String>,
    /// Host patterns (`[scheme://]host-glob[:port]`, required).
    #[serde(default)]
    pub hosts: Vec<String>,
    /// URL path globs, case-sensitive, each starting with `/` (required).
    #[serde(default)]
    pub paths: Vec<String>,
}

/// A validated `[[read_requests]]` entry.
#[derive(Debug, Clone)]
pub struct ReadRequest {
    /// `level/id`, stable for audit.
    pub id: String,
    /// Level the entry came from: it relaxes only `read_only` rules of this or a lower level.
    pub level: Level,
    pub(crate) methods: Vec<String>,
    pub(crate) hosts: Vec<HostEntry>,
    pub(crate) paths: Vec<String>,
}

impl ReadRequestSpec {
    /// Validate and compile an entry at `level`.
    pub fn compile(&self, level: Level) -> Result<ReadRequest, PolicyError> {
        let id = self.id.trim();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(PolicyError::Invalid(format!(
                "read_requests id {:?} must be non-empty printable ASCII",
                self.id
            )));
        }
        // Every field is required: an entry must not turn every POST anywhere into a read.
        if self.methods.is_empty() || self.hosts.is_empty() || self.paths.is_empty() {
            return Err(PolicyError::Invalid(format!(
                "read_requests {id}: methods, hosts and paths are all required"
            )));
        }
        if let Some(p) = self.paths.iter().find(|p| !p.starts_with('/')) {
            return Err(PolicyError::Invalid(format!(
                "read_requests {id}: path {p:?} must start with `/`"
            )));
        }
        Ok(ReadRequest {
            id: format!("{}/{id}", level.as_str()),
            level,
            methods: methods(&self.methods)?,
            hosts: hosts(&self.hosts)?,
            paths: self.paths.clone(),
        })
    }
}

impl ReadRequest {
    /// The entry's patterns, for display.
    pub fn describe(&self) -> String {
        format!(
            "{} {} {}",
            self.methods.join("|"),
            self.hosts
                .iter()
                .map(HostEntry::as_str)
                .collect::<Vec<_>>()
                .join("|"),
            self.paths.join("|")
        )
    }
}

/// A policy file (`version = 1`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyFile {
    /// Format version; must be 1.
    pub version: u32,
    /// Free-text name shown by `rigel policy explain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Execution locations.
    #[serde(default)]
    pub execution: ExecutionSpec,
    /// Plugin allow/deny lists.
    #[serde(default)]
    pub plugins: PluginsSpec,
    /// Collection-policy discovery.
    #[serde(default)]
    pub discovery: DiscoverySpec,
    /// Rules.
    #[serde(default, rename = "rule", skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<RuleSpec>,
    /// Requests that count as reads under `read_only` rules of this or a lower level.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_requests: Vec<ReadRequestSpec>,
    /// Managed update settings (`[updates]`), validated and enforced by `rigel-update`
    /// (ADR 0018). Kept here so one machine policy file can hold both; not used by rules.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub updates: std::collections::BTreeMap<String, UpdateValue>,
}

/// A value in the `[updates]` table (every update key is a bool or a string).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UpdateValue {
    /// `enabled`, `auto_download`.
    Bool(bool),
    /// `channel`, `pin_version`, `base_url`.
    Text(String),
}

/// A validated rule.
#[derive(Debug, Clone)]
pub struct Rule {
    /// `level/id`, stable for audit.
    pub id: String,
    /// Level the rule came from.
    pub level: Level,
    /// Free-text note.
    pub description: Option<String>,
    pub(crate) envs: Vec<String>,
    pub(crate) collections: Vec<String>,
    pub(crate) hosts: Vec<HostEntry>,
    pub(crate) methods: Vec<String>,
    pub(crate) allow_hosts: Option<Vec<HostEntry>>,
    pub(crate) allow_cidrs: Option<Vec<Cidr>>,
    pub(crate) deny_hosts: Vec<HostEntry>,
    pub(crate) deny_cidrs: Vec<Cidr>,
    pub(crate) no_private_networks: bool,
    pub(crate) allow_methods: Option<Vec<String>>,
    pub(crate) deny_methods: Vec<String>,
    /// Set by `read_only = true`: a request classified as a read counts as a `GET`.
    pub(crate) read_only: bool,
    pub(crate) require_tls: bool,
    pub(crate) max_timeout_ms: Option<u64>,
    pub(crate) max_response_bytes: Option<u64>,
    pub(crate) forbid_insecure_tls: bool,
    pub(crate) forbid_request_proxy: bool,
    pub(crate) forbid_secret_export: bool,
    pub(crate) confirm: bool,
    pub(crate) require_auth: bool,
    pub(crate) require_openapi_validation: bool,
    pub(crate) require_breaking_change_gate: bool,
}

impl Rule {
    pub(crate) fn has_host_effect(&self) -> bool {
        self.allow_hosts.is_some()
            || self.allow_cidrs.is_some()
            || !self.deny_hosts.is_empty()
            || !self.deny_cidrs.is_empty()
            || self.no_private_networks
    }
}

/// Execution or plugin list tied to its level, for audit.
pub(crate) type LevelList = (Level, Vec<String>);

/// The effective policy: every rule of every level that applies. Merging only
/// ever adds restrictions, so a decision can only get stricter.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// Names of the merged files, in level order.
    pub names: Vec<String>,
    pub(crate) rules: Vec<Rule>,
    pub(crate) read_requests: Vec<ReadRequest>,
    pub(crate) execution: Vec<LevelList>,
    pub(crate) plugin_allow: Vec<LevelList>,
    pub(crate) plugin_deny: Vec<LevelList>,
    pub(crate) collection_policy: Option<bool>,
}

const READ_METHODS: [&str; 3] = ["GET", "HEAD", "OPTIONS"];

fn method_token(m: &str) -> Result<String, PolicyError> {
    let ok = !m.is_empty()
        && m.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    if ok {
        Ok(m.to_ascii_uppercase())
    } else {
        Err(PolicyError::Invalid(format!("invalid method {m:?}")))
    }
}

fn methods(list: &[String]) -> Result<Vec<String>, PolicyError> {
    list.iter().map(|m| method_token(m)).collect()
}

fn hosts(list: &[String]) -> Result<Vec<HostEntry>, PolicyError> {
    list.iter()
        .map(|h| HostEntry::parse(h).map_err(PolicyError::Invalid))
        .collect()
}

fn cidrs(list: &[String]) -> Result<Vec<Cidr>, PolicyError> {
    list.iter()
        .map(|c| Cidr::parse(c).map_err(PolicyError::Invalid))
        .collect()
}

fn globs(list: &[String], what: &str) -> Result<Vec<String>, PolicyError> {
    list.iter()
        .map(|g| {
            if g.trim().is_empty() {
                Err(PolicyError::Invalid(format!("empty {what} pattern")))
            } else {
                Ok(g.to_lowercase())
            }
        })
        .collect()
}

impl RuleSpec {
    /// Validate and compile a rule at `level`.
    pub fn compile(&self, level: Level) -> Result<Rule, PolicyError> {
        let id = self.id.trim();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(PolicyError::Invalid(format!(
                "rule id {:?} must be non-empty printable ASCII",
                self.id
            )));
        }
        let mut allow_methods = self.allow_methods.as_deref().map(methods).transpose()?;
        if self.read_only {
            let ro: Vec<String> = READ_METHODS.iter().map(|m| (*m).to_owned()).collect();
            allow_methods = Some(match allow_methods {
                Some(m) => m.into_iter().filter(|x| ro.contains(x)).collect(),
                None => ro,
            });
        }
        if let Some(ms) = self.max_timeout_ms
            && ms == 0
        {
            return Err(PolicyError::Invalid(format!(
                "rule {id}: max_timeout_ms must be positive"
            )));
        }
        let rule = Rule {
            id: format!("{}/{id}", level.as_str()),
            level,
            description: self.description.clone(),
            envs: globs(&self.envs, "env")?,
            collections: globs(&self.collections, "collection")?,
            hosts: hosts(&self.hosts)?,
            methods: methods(&self.methods)?,
            allow_hosts: self.allow_hosts.as_deref().map(hosts).transpose()?,
            allow_cidrs: self.allow_cidrs.as_deref().map(cidrs).transpose()?,
            deny_hosts: hosts(&self.deny_hosts)?,
            deny_cidrs: cidrs(&self.deny_cidrs)?,
            no_private_networks: self.no_private_networks,
            allow_methods,
            deny_methods: methods(&self.deny_methods)?,
            read_only: self.read_only,
            require_tls: self.require_tls,
            max_timeout_ms: self.max_timeout_ms,
            max_response_bytes: self.max_response_bytes,
            forbid_insecure_tls: self.forbid_insecure_tls,
            forbid_request_proxy: self.forbid_request_proxy,
            forbid_secret_export: self.forbid_secret_export,
            confirm: self.confirm,
            require_auth: self.require_auth,
            require_openapi_validation: self.require_openapi_validation,
            require_breaking_change_gate: self.require_breaking_change_gate,
        };
        let has_effect = rule.has_host_effect()
            || rule.allow_methods.is_some()
            || !rule.deny_methods.is_empty()
            || rule.require_tls
            || rule.max_timeout_ms.is_some()
            || rule.max_response_bytes.is_some()
            || rule.forbid_insecure_tls
            || rule.forbid_request_proxy
            || rule.forbid_secret_export
            || rule.confirm
            || rule.require_auth
            || rule.require_openapi_validation
            || rule.require_breaking_change_gate;
        if !has_effect {
            return Err(PolicyError::Invalid(format!(
                "rule {id} has no effect (scope fields only select requests)"
            )));
        }
        Ok(rule)
    }
}

impl PolicyFile {
    /// Parse a policy file's text.
    pub fn parse(text: &str) -> Result<PolicyFile, PolicyError> {
        // Read the version first so a future format gets a clear message
        // rather than an "unknown field" error.
        if let Ok(v) = toml::from_str::<toml::Table>(text) {
            match v.get("version").and_then(toml::Value::as_integer) {
                Some(1) => {}
                Some(n) => {
                    return Err(PolicyError::Version(n.clamp(0, i64::from(u32::MAX)) as u32));
                }
                None => return Err(PolicyError::Parse("missing `version = 1`".into())),
            }
        }
        let f: PolicyFile = toml::from_str(text)
            .map_err(|e| PolicyError::Parse(e.to_string().trim().to_owned()))?;
        if f.version != POLICY_VERSION {
            return Err(PolicyError::Version(f.version));
        }
        Ok(f)
    }

    /// Validate the file and compile it at `level`.
    pub fn compile(&self, level: Level) -> Result<Policy, PolicyError> {
        let mut seen = std::collections::BTreeSet::new();
        let mut rules = Vec::with_capacity(self.rules.len());
        for r in &self.rules {
            if !seen.insert(r.id.trim().to_owned()) {
                return Err(PolicyError::Invalid(format!(
                    "duplicate rule id {:?}",
                    r.id
                )));
            }
            rules.push(r.compile(level)?);
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut read_requests = Vec::with_capacity(self.read_requests.len());
        for r in &self.read_requests {
            if !seen.insert(r.id.trim().to_owned()) {
                return Err(PolicyError::Invalid(format!(
                    "duplicate read_requests id {:?}",
                    r.id
                )));
            }
            read_requests.push(r.compile(level)?);
        }
        let list = |l: &Option<Vec<String>>, what: &str| -> Result<Vec<LevelList>, PolicyError> {
            match l {
                Some(l) => Ok(vec![(level, globs(l, what)?)]),
                None => Ok(vec![]),
            }
        };
        let plugin_deny = if self.plugins.deny.is_empty() {
            vec![]
        } else {
            vec![(level, globs(&self.plugins.deny, "plugin")?)]
        };
        Ok(Policy {
            names: self.name.iter().cloned().collect(),
            rules,
            read_requests,
            execution: list(&self.execution.allow, "execution location")?,
            plugin_allow: list(&self.plugins.allow, "plugin")?,
            plugin_deny,
            collection_policy: self.discovery.collection_policy,
        })
    }
}

impl Policy {
    /// Parse and validate a policy file at `level`.
    pub fn parse(text: &str, level: Level) -> Result<Policy, PolicyError> {
        PolicyFile::parse(text)?.compile(level)
    }

    /// Build a policy from rules built in code.
    pub fn from_rules(level: Level, rules: &[RuleSpec]) -> Result<Policy, PolicyError> {
        PolicyFile {
            version: POLICY_VERSION,
            rules: rules.to_vec(),
            ..PolicyFile::default()
        }
        .compile(level)
    }

    /// Merge policies of different levels (org first). Merging concatenates
    /// rules and intersects the list settings, so the result is never more
    /// permissive than any input: a lower level cannot loosen a higher one.
    pub fn merge(parts: Vec<Policy>) -> Policy {
        let mut out = Policy::default();
        for p in parts {
            out.merge_in(p);
        }
        out.rules.sort_by_key(|r| r.level); // stable: file order within a level
        out.read_requests.sort_by_key(|r| r.level);
        out
    }

    /// Add another policy's restrictions to this one.
    pub fn merge_in(&mut self, other: Policy) {
        self.names.extend(other.names);
        self.rules.extend(other.rules);
        self.read_requests.extend(other.read_requests);
        self.execution.extend(other.execution);
        self.plugin_allow.extend(other.plugin_allow);
        self.plugin_deny.extend(other.plugin_deny);
        self.collection_policy = match (self.collection_policy, other.collection_policy) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (a, b) => a.or(b),
        };
    }

    /// The rules, highest level first.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The `[[read_requests]]` entries, highest level first.
    pub fn read_requests(&self) -> &[ReadRequest] {
        &self.read_requests
    }

    /// True when there is nothing to enforce.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
            && self.execution.is_empty()
            && self.plugin_allow.is_empty()
            && self.plugin_deny.is_empty()
    }

    /// What the loaded policies say about reading a collection's own policy
    /// file: `Some(false)` forbids it, `Some(true)` permits it, `None` is silent.
    pub fn collection_policy(&self) -> Option<bool> {
        self.collection_policy
    }
}

pub(crate) fn any_glob(globs: &[String], text: &str) -> bool {
    globs.iter().any(|g| glob_match(g, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
version = 1
name = "acme"

[execution]
allow = ["local", "runner:ci-*"]

[plugins]
allow = ["acme.*"]
deny = ["*.unsafe"]

[discovery]
collection_policy = true

[[rule]]
id = "prod-read-only"
envs = ["prod*"]
read_only = true

[[rule]]
id = "no-private"
no_private_networks = true
deny_cidrs = ["169.254.0.0/16", "fd00::/8"]
"#;

    #[test]
    fn parses_a_full_file() {
        let p = Policy::parse(FULL, Level::Org).unwrap();
        assert_eq!(p.rules().len(), 2);
        assert_eq!(p.rules()[0].id, "org/prod-read-only");
        assert_eq!(p.collection_policy(), Some(true));
        assert!(!p.is_empty());
    }

    #[test]
    fn version_is_required_and_checked() {
        assert!(matches!(
            Policy::parse("[[rule]]\nid=\"a\"\nconfirm=true", Level::Org),
            Err(PolicyError::Parse(_))
        ));
        assert_eq!(
            Policy::parse("version = 2", Level::Org).unwrap_err(),
            PolicyError::Version(2)
        );
        assert!(Policy::parse("version = 1", Level::Org).unwrap().is_empty());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        for bad in [
            "version = 1\nbogus = 1",
            "version = 1\n[[rule]]\nid=\"a\"\nconfirm=true\nallow_override=true",
            "version = 1\n[execution]\nfoo=[]",
        ] {
            assert!(
                matches!(Policy::parse(bad, Level::Org), Err(PolicyError::Parse(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn invalid_rules_are_rejected() {
        let rule = |body: &str| format!("version = 1\n[[rule]]\nid = \"r\"\n{body}");
        for bad in [
            rule(""),                                  // no effect
            rule("envs = [\"x\"]"),                    // scope only
            rule("deny_cidrs = [\"10.0.0.0/40\"]"),
            rule("deny_hosts = [\"10.0.0.0/8\"]"),
            rule("deny_methods = [\"BAD METHOD\"]"),
            rule("max_timeout_ms = 0"),
            rule("allow_hosts = [\"a.b:99999\"]"),
            "version = 1\n[[rule]]\nid = \"\"\nconfirm = true".to_owned(),
            "version = 1\n[[rule]]\nid = \"a\"\nconfirm = true\n[[rule]]\nid = \"a\"\nconfirm = true"
                .to_owned(),
        ] {
            assert!(
                matches!(Policy::parse(&bad, Level::Org), Err(PolicyError::Invalid(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn read_only_intersects_allow_methods() {
        let p = Policy::parse(
            "version = 1\n[[rule]]\nid=\"r\"\nread_only=true\nallow_methods=[\"get\",\"post\"]",
            Level::Org,
        )
        .unwrap();
        assert_eq!(p.rules()[0].allow_methods, Some(vec!["GET".to_owned()]));
    }

    #[test]
    fn collection_policy_false_wins() {
        let a = Policy::parse(
            "version = 1\n[discovery]\ncollection_policy = false",
            Level::Org,
        )
        .unwrap();
        let b = Policy::parse(
            "version = 1\n[discovery]\ncollection_policy = true",
            Level::Team,
        )
        .unwrap();
        assert_eq!(Policy::merge(vec![a, b]).collection_policy(), Some(false));
    }

    #[test]
    fn merge_orders_rules_by_level() {
        let l = Policy::parse(
            "version = 1\n[[rule]]\nid=\"l\"\nconfirm=true",
            Level::Local,
        )
        .unwrap();
        let o = Policy::parse("version = 1\n[[rule]]\nid=\"o\"\nconfirm=true", Level::Org).unwrap();
        let m = Policy::merge(vec![l, o]);
        let ids: Vec<_> = m.rules().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["org/o", "local/l"]);
    }

    #[test]
    fn updates_table_is_accepted_and_round_trips() {
        let f = PolicyFile::parse("version = 1\n[updates]\nenabled = false\nchannel = \"beta\"\n")
            .unwrap();
        assert_eq!(f.updates.get("enabled"), Some(&UpdateValue::Bool(false)));
        let text = toml::to_string(&f).unwrap();
        assert_eq!(PolicyFile::parse(&text).unwrap(), f);
        assert!(f.compile(Level::Org).is_ok());
    }
}
