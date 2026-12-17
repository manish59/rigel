//! Evaluation: turn a [`Policy`] and a context into a [`Decision`].

use std::fmt;

use crate::matching::{Target, TargetHost, glob_match};
use crate::model::{Policy, ReadRequest, Rule, any_glob};
use crate::reads::{ContentRead, path_glob};

/// Why a decision was made: the rule that decided and a deterministic message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    /// Rule id (`level/id`, or `level/execution`, `level/plugins`).
    pub rule: String,
    /// What was refused or needs confirmation.
    pub message: String,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} [rule {}]", self.message, self.rule)
    }
}

/// What the policy says about one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Go ahead.
    Allow,
    /// Refused.
    Deny(Reason),
    /// Needs a human's approval first.
    Confirm(Reason),
}

impl Decision {
    /// 0 allow, 1 confirm, 2 deny: a larger value is stricter.
    pub fn severity(&self) -> u8 {
        match self {
            Decision::Allow => 0,
            Decision::Confirm(_) => 1,
            Decision::Deny(_) => 2,
        }
    }

    /// Short label for audit logs: `allow`, `confirm <rule>` or `deny <rule>`.
    pub fn label(&self) -> String {
        match self {
            Decision::Allow => "allow".into(),
            Decision::Confirm(r) => format!("confirm {}", r.rule),
            Decision::Deny(r) => format!("deny {}", r.rule),
        }
    }
}

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Needs confirmation.
    Confirm,
    /// Refused.
    Deny,
}

/// One rule firing against one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Request name for run-level findings.
    pub request: Option<String>,
    /// Deny or confirm.
    pub severity: Severity,
    /// The rule and message.
    pub reason: Reason,
}

/// Fold findings into the strictest decision (the first one of that severity).
pub fn decide(findings: &[Finding]) -> Decision {
    if let Some(f) = findings.iter().find(|f| f.severity == Severity::Deny) {
        return Decision::Deny(f.reason.clone());
    }
    if let Some(f) = findings.iter().find(|f| f.severity == Severity::Confirm) {
        return Decision::Confirm(f.reason.clone());
    }
    Decision::Allow
}

/// One outgoing request, as far as it is known.
#[derive(Debug, Clone)]
pub struct SendContext<'a> {
    /// HTTP method.
    pub method: &'a str,
    /// Absolute URL.
    pub url: &'a str,
    /// Active environment name.
    pub environment: Option<&'a str>,
    /// Collection name.
    pub collection: Option<&'a str>,
    /// Request timeout, when set.
    pub timeout_ms: Option<u64>,
    /// `false` when the request turns TLS verification off.
    pub verify_tls: bool,
    /// `true` when the request sets its own proxy.
    pub request_proxy: bool,
    /// Whether the request carries authentication; `None` = not known.
    pub has_auth: Option<bool>,
    /// The host is not known yet (URL still has `{{variables}}`): host
    /// restrictions are left to the per-send guard.
    pub host_deferred: bool,
    /// What the request's content says about it only reading (ADR 0047). A `read_only` rule
    /// lets a send whose method is not a read method through when this is a
    /// [`ContentRead::Read`], or when a `[[read_requests]]` entry of the rule's level or a
    /// higher one matches it.
    pub content: ContentRead,
    target: Option<Target>,
}

impl<'a> SendContext<'a> {
    /// A send of `method` to `url` with nothing else known.
    pub fn new(method: &'a str, url: &'a str) -> Self {
        SendContext {
            method,
            url,
            environment: None,
            collection: None,
            timeout_ms: None,
            verify_tls: true,
            request_proxy: false,
            has_auth: None,
            host_deferred: false,
            content: ContentRead::NotInspected,
            target: Target::parse(url),
        }
    }

    /// A send known only by host (no scheme or port).
    pub fn for_host(method: &'a str, host: Option<&'a str>) -> Self {
        let mut c = Self::new(method, "");
        c.target = host.and_then(Target::from_host);
        c
    }

    /// Like [`new`](Self::new) for a URL that may still hold `{{variables}}`, or none at all
    /// (a database, Kafka or other item whose host comes from a connection file and is
    /// checked when the connection opens, RIGEL-AUDIT-084).
    pub fn preflight(method: &'a str, url: &'a str) -> Self {
        let mut c = Self::new(method, url);
        c.host_deferred = c.target.is_none() && (url.contains("{{") || url.trim().is_empty());
        c
    }

    /// The parsed destination, if any.
    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    /// Replace the parsed destination.
    pub fn with_target(mut self, t: Option<Target>) -> Self {
        self.target = t;
        self
    }
}

/// A request as a run would send it, for preflight checks.
#[derive(Debug, Clone)]
pub struct RequestFacts {
    /// Name or path, for messages.
    pub name: String,
    /// HTTP method.
    pub method: String,
    /// URL, with variables resolved where possible.
    pub url: String,
    /// Timeout set on the request.
    pub timeout_ms: Option<u64>,
    /// `false` when TLS verification is off.
    pub verify_tls: bool,
    /// The request (or its collection) sets its own proxy.
    pub request_proxy: bool,
    /// The request has effective authentication.
    pub has_auth: bool,
    /// What its content says about it only reading ([`crate::classify_model_with`]).
    pub content: ContentRead,
}

/// Where a run happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// This machine.
    Local,
    /// A named private runner.
    Runner(String),
}

impl Location {
    /// `local` or `runner:<label>`.
    pub fn as_policy_string(&self) -> String {
        match self {
            Location::Local => "local".into(),
            Location::Runner(l) => format!("runner:{l}"),
        }
    }
}

/// A whole run, evaluated before anything is sent.
#[derive(Debug, Clone)]
pub struct RunContext<'a> {
    /// Active environment name.
    pub environment: Option<&'a str>,
    /// Collection name.
    pub collection: Option<&'a str>,
    /// Where the run executes.
    pub location: Location,
    /// Every request the run may send.
    pub requests: Vec<RequestFacts>,
}

/// What is being written out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    /// A file on disk (collection export, environment export, report).
    File,
    /// Standard output or a log.
    Print,
    /// A network destination (webhook, SIEM, sync).
    Network,
}

/// Something about to be exported or printed.
#[derive(Debug, Clone)]
pub struct ExportContext<'a> {
    /// Destination kind.
    pub kind: ExportKind,
    /// What is exported (`environment`, `report`, ...), for messages.
    pub what: &'a str,
    /// Environment name.
    pub environment: Option<&'a str>,
    /// Collection name.
    pub collection: Option<&'a str>,
    /// `true` when secret values would be included.
    pub includes_secrets: bool,
}

/// A plugin about to load.
#[derive(Debug, Clone)]
pub struct PluginContext<'a> {
    /// Plugin id, e.g. `acme.linter`.
    pub id: &'a str,
}

/// Checks that other lanes run, recorded here as obligations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Obligations {
    /// Responses must be validated against the OpenAPI spec.
    pub openapi_validation: bool,
    /// A breaking-change check must pass before a run.
    pub breaking_change_gate: bool,
    /// Rule ids that set an obligation.
    pub rules: Vec<String>,
}

/// Ceilings the policy sets for a scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// Longest timeout allowed.
    pub max_timeout_ms: Option<u64>,
    /// Largest response body allowed.
    pub max_response_bytes: Option<u64>,
}

fn min_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn find(rule: &Rule, severity: Severity, message: String) -> Finding {
    Finding {
        request: None,
        severity,
        reason: Reason {
            rule: rule.id.clone(),
            message,
        },
    }
}

fn is_tls(scheme: &str) -> bool {
    matches!(scheme, "https" | "wss")
}

/// Whether a `read_only` rule lets a send whose method it does not allow through as a read.
enum Relief {
    /// Counted as a read, for this reason.
    Read(String),
    /// Preflight: decided by the per-send guard on the resolved content.
    Deferred,
    /// Not a read.
    None,
}

impl ReadRequest {
    fn matches(&self, ctx: &SendContext<'_>, method: &str) -> bool {
        if !self.methods.iter().any(|m| m == method) {
            return false;
        }
        let Some(t) = ctx.target() else {
            return false;
        };
        if !self.hosts.iter().any(|h| h.matches(t)) {
            return false;
        }
        let Ok(u) = url::Url::parse(ctx.url) else {
            return false;
        };
        self.paths.iter().any(|p| path_glob(p, u.path()))
    }
}

impl Rule {
    /// ADR 0047: a send this `read_only` rule would refuse for its method still counts as a
    /// read when a built-in classifier says so, or when a `[[read_requests]]` entry from this
    /// rule's level or a higher one matches it. A lower level never relaxes a higher rule.
    fn read_relief(&self, ctx: &SendContext<'_>, method: &str, reads: &[ReadRequest]) -> Relief {
        let acts_as_get = self
            .allow_methods
            .as_ref()
            .is_some_and(|a| a.iter().any(|m| m == "GET"));
        if !self.read_only || !acts_as_get {
            return Relief::None;
        }
        match &ctx.content {
            ContentRead::Read(r) => Relief::Read(r.clone()),
            ContentRead::Deferred => Relief::Deferred,
            // The headers were seen and carry no method override.
            ContentRead::NotRead(_) => reads
                .iter()
                .find(|e| e.level <= self.level && e.matches(ctx, method))
                .map_or(Relief::None, |e| Relief::Read(format!("policy:{}", e.id))),
            ContentRead::MethodOverride | ContentRead::NotInspected => Relief::None,
        }
    }

    fn scope_env_collection(&self, env: Option<&str>, collection: Option<&str>) -> bool {
        (self.envs.is_empty() || any_glob(&self.envs, env.unwrap_or("")))
            && (self.collections.is_empty()
                || any_glob(&self.collections, collection.unwrap_or("")))
    }

    fn applies_to_send(&self, ctx: &SendContext<'_>) -> bool {
        if !self.scope_env_collection(ctx.environment, ctx.collection) {
            return false;
        }
        if !self.methods.is_empty()
            && !self
                .methods
                .iter()
                .any(|m| m.eq_ignore_ascii_case(ctx.method))
        {
            return false;
        }
        if self.hosts.is_empty() {
            return true;
        }
        // An unknown host cannot be shown to be out of scope: fail closed.
        match ctx.target() {
            None => true,
            Some(t) => self.hosts.iter().any(|h| h.matches(t)),
        }
    }

    fn check_send(
        &self,
        ctx: &SendContext<'_>,
        read_requests: &[ReadRequest],
        out: &mut Vec<Finding>,
        reads: &mut Vec<String>,
    ) {
        let method = ctx.method.to_ascii_uppercase();
        let env = ctx.environment.unwrap_or("(none)");
        if self.has_host_effect() {
            match ctx.target() {
                None if ctx.host_deferred => {}
                None => out.push(find(
                    self,
                    Severity::Deny,
                    "request host could not be determined and a host policy is set".into(),
                )),
                Some(t) => self.check_host(t, out),
            }
        }
        if self.deny_methods.contains(&method) {
            out.push(find(
                self,
                Severity::Deny,
                format!("method {method} is denied in environment {env:?}"),
            ));
        }
        if let Some(allowed) = &self.allow_methods
            && !allowed.contains(&method)
        {
            match self.read_relief(ctx, &method, read_requests) {
                Relief::Read(r) => reads.push(r),
                Relief::Deferred => {}
                Relief::None => {
                    let hint = if self.read_only {
                        "; not classifiable as a read (an administrator can add a \
                         [[read_requests]] entry)"
                    } else {
                        ""
                    };
                    out.push(find(
                        self,
                        Severity::Deny,
                        format!(
                            "method {method} is not allowed in environment {env:?} (allowed: {}){hint}",
                            allowed.join(", ")
                        ),
                    ));
                }
            }
        }
        if self.require_tls {
            let scheme = match ctx.target() {
                Some(t) => t.scheme.clone(),
                None => ctx
                    .url
                    .split_once("://")
                    .map(|(s, _)| s.to_ascii_lowercase()),
            };
            if scheme.as_deref().is_some_and(|s| !is_tls(s)) {
                out.push(find(
                    self,
                    Severity::Deny,
                    format!(
                        "TLS is required but the request uses {}",
                        scheme.unwrap_or_default()
                    ),
                ));
            }
        }
        if let (Some(max), Some(t)) = (self.max_timeout_ms, ctx.timeout_ms)
            && t > max
        {
            out.push(find(
                self,
                Severity::Deny,
                format!("timeout {t} ms exceeds the maximum of {max} ms"),
            ));
        }
        if self.forbid_insecure_tls && !ctx.verify_tls {
            out.push(find(
                self,
                Severity::Deny,
                "verify_tls = false is forbidden".into(),
            ));
        }
        if self.forbid_request_proxy && ctx.request_proxy {
            out.push(find(
                self,
                Severity::Deny,
                "request-level proxies are forbidden".into(),
            ));
        }
        if self.require_auth && ctx.has_auth == Some(false) {
            out.push(find(
                self,
                Severity::Deny,
                "the request must carry authentication".into(),
            ));
        }
        if self.confirm {
            let host = ctx
                .target()
                .map_or_else(|| "(unknown host)".to_owned(), Target::host_display);
            out.push(find(
                self,
                Severity::Confirm,
                format!("{method} to {host} needs confirmation (environment {env})"),
            ));
        }
    }

    fn check_host(&self, t: &Target, out: &mut Vec<Finding>) {
        if let Some(h) = self.deny_hosts.iter().find(|h| h.matches(t)) {
            out.push(find(
                self,
                Severity::Deny,
                format!("{} is denied ({})", t.display(), h.as_str()),
            ));
        }
        if let TargetHost::Ip(ip) = &t.host
            && let Some(c) = self.deny_cidrs.iter().find(|c| c.contains(*ip))
        {
            let _ = c;
            out.push(find(
                self,
                Severity::Deny,
                format!("{} is in a denied network", t.display()),
            ));
        }
        if self.no_private_networks && t.is_private() {
            out.push(find(
                self,
                Severity::Deny,
                format!("{} is a private network address", t.display()),
            ));
        }
        if self.allow_hosts.is_some() || self.allow_cidrs.is_some() {
            let by_host = self
                .allow_hosts
                .as_ref()
                .is_some_and(|l| l.iter().any(|h| h.matches(t)));
            let by_cidr = match (&t.host, &self.allow_cidrs) {
                (TargetHost::Ip(ip), Some(l)) => l.iter().any(|c| c.contains(*ip)),
                _ => false,
            };
            if !(by_host || by_cidr) {
                out.push(find(
                    self,
                    Severity::Deny,
                    format!("{} is not in allowed_hosts", t.display()),
                ));
            }
        }
    }
}

fn limits_of<'r>(rules: impl Iterator<Item = &'r Rule>) -> Limits {
    rules.fold(Limits::default(), |l, r| Limits {
        max_timeout_ms: min_opt(l.max_timeout_ms, r.max_timeout_ms),
        max_response_bytes: min_opt(l.max_response_bytes, r.max_response_bytes),
    })
}

impl Policy {
    /// Every rule that fires for one send, in rule order.
    pub fn send_findings(&self, ctx: &SendContext<'_>) -> Vec<Finding> {
        self.send_eval(ctx).0
    }

    /// Findings, and the reasons `read_only` rules counted the send as a read.
    fn send_eval(&self, ctx: &SendContext<'_>) -> (Vec<Finding>, Vec<String>) {
        let mut out = Vec::new();
        let mut reads = Vec::new();
        for r in self.rules.iter().filter(|r| r.applies_to_send(ctx)) {
            r.check_send(ctx, &self.read_requests, &mut out, &mut reads);
        }
        (out, reads)
    }

    /// Decide one send, with the reason it was allowed as a read despite its method
    /// (`graphql:query`, `sql:select:<api>`, `policy:<level>/<id>`) when a `read_only` rule
    /// counted it as one.
    pub fn evaluate_send_explained(&self, ctx: &SendContext<'_>) -> (Decision, Option<String>) {
        let (findings, reads) = self.send_eval(ctx);
        let d = decide(&findings);
        let read = match d {
            Decision::Allow => reads.into_iter().next(),
            _ => None,
        };
        (d, read)
    }

    /// True when some rule is `read_only`, so a send's content can matter.
    pub fn has_read_only(&self) -> bool {
        self.rules.iter().any(|r| r.read_only)
    }

    /// Judge one address a host name resolved to. Only the address rules
    /// apply (`deny_cidrs`, `no_private_networks`): host allow-lists were
    /// already decided on the name, and a public name that resolves to a
    /// private address is exactly what these rules must catch.
    pub fn evaluate_resolved(&self, ctx: &SendContext<'_>, ip: std::net::IpAddr) -> Decision {
        let ip = crate::matching::normalize_ip(ip);
        let mut out = Vec::new();
        for r in self.rules.iter().filter(|r| r.applies_to_send(ctx)) {
            if r.deny_cidrs.iter().any(|c| c.contains(ip)) {
                out.push(find(
                    r,
                    Severity::Deny,
                    format!("{} resolves to {ip}, which is in a denied network", ctx.url),
                ));
            }
            if r.no_private_networks && crate::matching::is_private_ip(ip) {
                out.push(find(
                    r,
                    Severity::Deny,
                    format!("{} resolves to private network address {ip}", ctx.url),
                ));
            }
        }
        decide(&out)
    }

    /// Decide one send (also used per redirect hop).
    pub fn evaluate_send(&self, ctx: &SendContext<'_>) -> Decision {
        decide(&self.send_findings(ctx))
    }

    /// Every finding for a run, request by request, before anything is sent.
    pub fn run_findings(&self, ctx: &RunContext<'_>) -> Vec<Finding> {
        let mut out = Vec::new();
        let loc = ctx.location.as_policy_string();
        for (level, list) in &self.execution {
            if !list.iter().any(|g| glob_match(g, &loc)) {
                out.push(Finding {
                    request: None,
                    severity: Severity::Deny,
                    reason: Reason {
                        rule: format!("{}/execution", level.as_str()),
                        message: format!(
                            "execution location {loc:?} is not allowed (allowed: {})",
                            list.join(", ")
                        ),
                    },
                });
            }
        }
        for req in &ctx.requests {
            let mut sc = SendContext::preflight(&req.method, &req.url);
            sc.environment = ctx.environment;
            sc.collection = ctx.collection;
            sc.timeout_ms = req.timeout_ms;
            sc.verify_tls = req.verify_tls;
            sc.request_proxy = req.request_proxy;
            sc.has_auth = Some(req.has_auth);
            sc.content = req.content.clone();
            for mut f in self.send_findings(&sc) {
                f.request = Some(req.name.clone());
                out.push(f);
            }
        }
        out
    }

    /// Requests of a run allowed as reads despite their method: (request, reason).
    pub fn run_reads(&self, ctx: &RunContext<'_>) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for req in &ctx.requests {
            let mut sc = SendContext::preflight(&req.method, &req.url);
            sc.environment = ctx.environment;
            sc.collection = ctx.collection;
            sc.content = req.content.clone();
            if let Some(r) = self.send_eval(&sc).1.into_iter().next() {
                out.push((req.name.clone(), r));
            }
        }
        out
    }

    /// Decide a whole run up front.
    pub fn evaluate_run(&self, ctx: &RunContext<'_>) -> Decision {
        decide(&self.run_findings(ctx))
    }

    /// Decide an export or print of environment or report data.
    pub fn evaluate_export(&self, ctx: &ExportContext<'_>) -> Decision {
        if !ctx.includes_secrets {
            return Decision::Allow;
        }
        for r in &self.rules {
            if r.forbid_secret_export
                && r.hosts.is_empty()
                && r.methods.is_empty()
                && r.scope_env_collection(ctx.environment, ctx.collection)
            {
                let verb = match ctx.kind {
                    ExportKind::Print => "printed",
                    ExportKind::File => "exported to a file",
                    ExportKind::Network => "sent over the network",
                };
                return Decision::Deny(Reason {
                    rule: r.id.clone(),
                    message: format!("secrets in {} may not be {verb}", ctx.what),
                });
            }
        }
        Decision::Allow
    }

    /// Decide whether a plugin may load.
    pub fn evaluate_plugin(&self, ctx: &PluginContext<'_>) -> Decision {
        for (level, list) in &self.plugin_deny {
            if list.iter().any(|g| glob_match(g, ctx.id)) {
                return Decision::Deny(Reason {
                    rule: format!("{}/plugins", level.as_str()),
                    message: format!("plugin {:?} is denied", ctx.id),
                });
            }
        }
        for (level, list) in &self.plugin_allow {
            if !list.iter().any(|g| glob_match(g, ctx.id)) {
                return Decision::Deny(Reason {
                    rule: format!("{}/plugins", level.as_str()),
                    message: format!("plugin {:?} is not in the plugin allow-list", ctx.id),
                });
            }
        }
        Decision::Allow
    }

    /// Obligations other lanes must honour for this environment and collection.
    pub fn obligations(&self, env: Option<&str>, collection: Option<&str>) -> Obligations {
        let mut o = Obligations::default();
        for r in self
            .rules
            .iter()
            .filter(|r| r.scope_env_collection(env, collection))
        {
            if r.require_openapi_validation || r.require_breaking_change_gate {
                o.openapi_validation |= r.require_openapi_validation;
                o.breaking_change_gate |= r.require_breaking_change_gate;
                o.rules.push(r.id.clone());
            }
        }
        o
    }

    /// The smallest timeout and response ceilings any rule sets for this
    /// environment and collection, whatever host a rule is scoped to: a
    /// client-wide clamp must hold for every host.
    pub fn limits(&self, env: Option<&str>, collection: Option<&str>) -> Limits {
        limits_of(
            self.rules
                .iter()
                .filter(|r| r.scope_env_collection(env, collection)),
        )
    }

    /// Ceilings that apply to one specific send.
    pub fn send_limits(&self, ctx: &SendContext<'_>) -> Limits {
        limits_of(self.rules.iter().filter(|r| r.applies_to_send(ctx)))
    }

    /// True if any rule judges resolved addresses (`no_private_networks`, `deny_cidrs`).
    pub fn restricts_addresses(&self) -> bool {
        self.rules
            .iter()
            .any(|r| r.no_private_networks || !r.deny_cidrs.is_empty())
    }

    /// True if `rule`-based restrictions exist that depend on the request's
    /// host, method or environment (a script could dodge them by changing the
    /// request).
    pub fn restricts_requests(&self) -> bool {
        self.rules.iter().any(|r| {
            r.has_host_effect()
                || r.allow_methods.is_some()
                || !r.deny_methods.is_empty()
                || r.require_tls
                || r.confirm
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Level;

    fn pol(body: &str) -> Policy {
        Policy::parse(&format!("version = 1\n{body}"), Level::Org).unwrap()
    }

    fn send<'a>(p: &Policy, env: Option<&'a str>, method: &'a str, url: &'a str) -> Decision {
        let mut c = SendContext::new(method, url);
        c.environment = env;
        p.evaluate_send(&c)
    }

    fn denied(d: &Decision) -> bool {
        matches!(d, Decision::Deny(_))
    }

    #[test]
    fn empty_policy_allows() {
        assert_eq!(
            send(&Policy::default(), None, "DELETE", "http://10.0.0.1/"),
            Decision::Allow
        );
    }

    #[test]
    fn prod_read_only() {
        let p = pol("[[rule]]\nid=\"prod-ro\"\nenvs=[\"prod*\"]\nread_only=true");
        assert_eq!(
            send(&p, Some("prod"), "GET", "https://a.example/"),
            Decision::Allow
        );
        let d = send(&p, Some("production-eu"), "post", "https://a.example/");
        let Decision::Deny(r) = d else { panic!() };
        assert_eq!(r.rule, "org/prod-ro");
        assert!(r.message.contains("method POST is not allowed"));
        assert_eq!(
            send(&p, Some("dev"), "POST", "https://a.example/"),
            Decision::Allow
        );
        // No environment selected: the scope does not match.
        assert_eq!(
            send(&p, None, "POST", "https://a.example/"),
            Decision::Allow
        );
    }

    #[test]
    fn deny_methods_message_names_the_method_and_env() {
        let p = pol("[[rule]]\nid=\"r\"\nenvs=[\"prod\"]\ndeny_methods=[\"delete\"]");
        let Decision::Deny(r) = send(&p, Some("prod"), "DELETE", "https://h/") else {
            panic!()
        };
        assert_eq!(r.message, "method DELETE is denied in environment \"prod\"");
        assert_eq!(
            r.to_string(),
            "method DELETE is denied in environment \"prod\" [rule org/r]"
        );
    }

    #[test]
    fn allowed_methods_per_host() {
        let p = pol(
            "[[rule]]\nid=\"r\"\nhosts=[\"api.example.com\"]\nallow_methods=[\"GET\",\"POST\"]",
        );
        assert_eq!(
            send(&p, None, "POST", "https://api.example.com/"),
            Decision::Allow
        );
        assert!(denied(&send(
            &p,
            None,
            "DELETE",
            "https://api.example.com/"
        )));
        assert_eq!(
            send(&p, None, "DELETE", "https://other.example.com/"),
            Decision::Allow
        );
        // Unknown host: the scope cannot be excluded, so the rule applies.
        assert!(denied(&send(&p, None, "DELETE", "not a url")));
    }

    #[test]
    fn host_allow_list_fails_closed() {
        let p = pol("[[rule]]\nid=\"r\"\nallow_hosts=[\"api.example.com\",\"*.corp.dev\"]");
        assert_eq!(
            send(&p, None, "GET", "https://api.example.com/"),
            Decision::Allow
        );
        assert_eq!(
            send(&p, None, "GET", "https://x.corp.dev/"),
            Decision::Allow
        );
        let Decision::Deny(r) = send(&p, None, "GET", "https://evil.com/") else {
            panic!()
        };
        assert!(r.message.contains("is not in allowed_hosts"), "{r}");
        assert!(denied(&send(&p, None, "GET", "garbage")));
    }

    #[test]
    fn deny_hosts_and_cidrs() {
        let p = pol(
            "[[rule]]\nid=\"r\"\ndeny_hosts=[\"*.evil.com\"]\ndeny_cidrs=[\"203.0.113.0/24\",\"2001:db8::/32\"]",
        );
        assert!(denied(&send(&p, None, "GET", "https://a.evil.com/")));
        assert!(denied(&send(&p, None, "GET", "https://203.0.113.9/")));
        assert!(denied(&send(&p, None, "GET", "https://[2001:db8::5]/")));
        assert_eq!(
            send(&p, None, "GET", "https://203.0.114.9/"),
            Decision::Allow
        );
    }

    #[test]
    fn allow_cidrs_union_with_hosts() {
        let p = pol(
            "[[rule]]\nid=\"r\"\nallow_cidrs=[\"10.1.0.0/16\"]\nallow_hosts=[\"api.example.com\"]",
        );
        assert_eq!(send(&p, None, "GET", "http://10.1.2.3/"), Decision::Allow);
        assert_eq!(
            send(&p, None, "GET", "https://api.example.com/"),
            Decision::Allow
        );
        assert!(denied(&send(&p, None, "GET", "http://10.2.0.1/")));
        assert!(denied(&send(&p, None, "GET", "https://other.example.com/")));
    }

    #[test]
    fn no_private_networks() {
        let p = pol("[[rule]]\nid=\"np\"\nno_private_networks=true");
        for u in [
            "http://127.0.0.1/",
            "http://localhost:3000/",
            "http://[::1]/",
            "http://10.0.0.5/",
            "http://169.254.169.254/latest/meta-data",
            "http://[::ffff:192.168.0.1]/",
            "http://2130706433/",
            "http://metadata/",
        ] {
            assert!(denied(&send(&p, None, "GET", u)), "{u}");
        }
        assert_eq!(
            send(&p, None, "GET", "https://api.example.com/"),
            Decision::Allow
        );
        assert_eq!(send(&p, None, "GET", "https://8.8.8.8/"), Decision::Allow);
    }

    /// Non-HTTP schemes leave an IPv4 literal unparsed (`url` gives `Host::Domain`), so the
    /// address rules used to see a name: `tcp://10.0.0.5` passed `no_private_networks`.
    #[test]
    fn ipv4_literals_of_any_scheme_are_addresses() {
        let p = pol("[[rule]]\nid=\"np\"\nno_private_networks=true");
        let d = pol("[[rule]]\nid=\"d\"\ndeny_cidrs=[\"10.0.0.0/8\"]");
        for u in [
            "tcp://10.0.0.5:22/",
            "postgres://10.0.0.5:5432/db",
            "redis://127.0.0.1:6379",
            "tcp://127.1:22/",
            "amqp://0x7f.0.0.1/",
        ] {
            assert!(
                denied(&send(&p, None, "GET", u)),
                "no_private_networks: {u}"
            );
        }
        assert!(denied(&send(&d, None, "GET", "tcp://10.0.0.5:22/")));
        assert_eq!(
            send(&p, None, "GET", "tcp://db.example.com:5432/"),
            Decision::Allow
        );
        assert_eq!(send(&p, None, "GET", "tcp://8.8.8.8:53/"), Decision::Allow);
    }

    #[test]
    fn require_tls_and_flags() {
        let p = pol(
            "[[rule]]\nid=\"t\"\nrequire_tls=true\nforbid_insecure_tls=true\nforbid_request_proxy=true\nmax_timeout_ms=5000\nrequire_auth=true",
        );
        assert_eq!(send(&p, None, "GET", "https://a.example/"), Decision::Allow);
        assert!(denied(&send(&p, None, "GET", "http://a.example/")));
        let mut c = SendContext::new("GET", "https://a.example/");
        c.verify_tls = false;
        assert!(denied(&p.evaluate_send(&c)));
        let mut c = SendContext::new("GET", "https://a.example/");
        c.request_proxy = true;
        assert!(denied(&p.evaluate_send(&c)));
        let mut c = SendContext::new("GET", "https://a.example/");
        c.timeout_ms = Some(5001);
        assert!(denied(&p.evaluate_send(&c)));
        c.timeout_ms = Some(5000);
        assert_eq!(p.evaluate_send(&c), Decision::Allow);
        c.has_auth = Some(false);
        assert!(denied(&p.evaluate_send(&c)));
        c.has_auth = Some(true);
        assert_eq!(p.evaluate_send(&c), Decision::Allow);
    }

    #[test]
    fn confirm_and_deny_precedence() {
        let p = pol("[[rule]]\nid=\"c\"\nenvs=[\"prod\"]\nmethods=[\"POST\"]\nconfirm=true");
        assert!(matches!(
            send(&p, Some("prod"), "POST", "https://h/"),
            Decision::Confirm(_)
        ));
        assert_eq!(send(&p, Some("prod"), "GET", "https://h/"), Decision::Allow);
        let p2 =
            pol("[[rule]]\nid=\"c\"\nconfirm=true\n[[rule]]\nid=\"d\"\ndeny_methods=[\"POST\"]");
        assert!(denied(&send(&p2, None, "POST", "https://h/")));
    }

    #[test]
    fn url_less_items_defer_their_host_check() {
        // RIGEL-AUDIT-084: a db/Kafka item has no URL; its host is checked at connect.
        let p = pol("[[rule]]\nid=\"r\"\nallow_hosts=[\"api.example.com\"]");
        let c = SendContext::preflight("QUERY", "");
        assert!(c.host_deferred);
        assert_eq!(p.evaluate_send(&c), Decision::Allow);
        // A real send with no host is still refused.
        assert!(denied(&p.evaluate_send(&SendContext::new("GET", ""))));
    }

    #[test]
    fn host_scoped_effects_skip_deferred_hosts_in_preflight() {
        let p = pol("[[rule]]\nid=\"r\"\nallow_hosts=[\"api.example.com\"]\nrequire_tls=true");
        let mut c = SendContext::preflight("GET", "{{base}}/users");
        assert!(c.host_deferred);
        assert_eq!(p.evaluate_send(&c), Decision::Allow);
        // The scheme is still known when it is written out.
        c = SendContext::preflight("GET", "http://{{host}}/users");
        assert!(denied(&p.evaluate_send(&c)));
    }

    #[test]
    fn run_checks_location_and_every_request() {
        let p = pol(
            "[execution]\nallow=[\"local\",\"runner:ci-*\"]\n[[rule]]\nid=\"t\"\nforbid_insecure_tls=true",
        );
        let req = |name: &str, verify: bool| RequestFacts {
            name: name.into(),
            method: "GET".into(),
            url: "https://a.example/".into(),
            timeout_ms: None,
            verify_tls: verify,
            request_proxy: false,
            has_auth: true,
            content: ContentRead::NotInspected,
        };
        let mut ctx = RunContext {
            environment: None,
            collection: None,
            location: Location::Runner("ci-eu".into()),
            requests: vec![req("a", true)],
        };
        assert_eq!(p.evaluate_run(&ctx), Decision::Allow);
        ctx.location = Location::Runner("laptop".into());
        let Decision::Deny(r) = p.evaluate_run(&ctx) else {
            panic!()
        };
        assert_eq!(r.rule, "org/execution");
        ctx.location = Location::Local;
        ctx.requests.push(req("b", false));
        let f = p.run_findings(&ctx);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].request.as_deref(), Some("b"));
    }

    #[test]
    fn export_and_print_secrets() {
        let p = pol("[[rule]]\nid=\"s\"\nenvs=[\"prod\"]\nforbid_secret_export=true");
        let ex = |env, kind, secrets| ExportContext {
            kind,
            what: "environment",
            environment: env,
            collection: None,
            includes_secrets: secrets,
        };
        assert!(denied(&p.evaluate_export(&ex(
            Some("prod"),
            ExportKind::File,
            true
        ))));
        assert!(denied(&p.evaluate_export(&ex(
            Some("prod"),
            ExportKind::Print,
            true
        ))));
        assert_eq!(
            p.evaluate_export(&ex(Some("prod"), ExportKind::File, false)),
            Decision::Allow
        );
        assert_eq!(
            p.evaluate_export(&ex(Some("dev"), ExportKind::File, true)),
            Decision::Allow
        );
    }

    #[test]
    fn plugins() {
        let p = pol("[plugins]\nallow=[\"acme.*\"]\ndeny=[\"acme.unsafe\"]");
        let d = |id: &str| p.evaluate_plugin(&PluginContext { id });
        assert_eq!(d("acme.lint"), Decision::Allow);
        assert!(denied(&d("acme.unsafe")));
        assert!(denied(&d("other.thing")));
        assert_eq!(
            Policy::default().evaluate_plugin(&PluginContext { id: "x" }),
            Decision::Allow
        );
    }

    #[test]
    fn obligations_and_limits() {
        let p = pol(
            "[[rule]]\nid=\"o\"\nenvs=[\"prod\"]\nrequire_openapi_validation=true\nrequire_breaking_change_gate=true\nmax_timeout_ms=3000\nmax_response_bytes=1000\n[[rule]]\nid=\"p\"\nmax_response_bytes=500",
        );
        let o = p.obligations(Some("prod"), None);
        assert!(o.openapi_validation && o.breaking_change_gate);
        assert_eq!(o.rules, ["org/o"]);
        assert_eq!(p.obligations(Some("dev"), None), Obligations::default());
        assert_eq!(
            p.limits(Some("prod"), None),
            Limits {
                max_timeout_ms: Some(3000),
                max_response_bytes: Some(500)
            }
        );
        assert_eq!(p.limits(Some("dev"), None).max_timeout_ms, None);
    }

    #[test]
    fn reasons_are_deterministic() {
        let p = pol("[[rule]]\nid=\"a\"\nrequire_tls=true\nno_private_networks=true");
        let c = SendContext::new("GET", "http://127.0.0.1:8080/x");
        assert_eq!(p.send_findings(&c), p.send_findings(&c));
        let f = p.send_findings(&c);
        assert_eq!(
            f[0].reason.message,
            "http://127.0.0.1:8080 is a private network address"
        );
    }
}
