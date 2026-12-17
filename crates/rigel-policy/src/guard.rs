//! The engine's `SendGuard`, backed by a [`Policy`].

use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use rigel_engine::net::AddressFilter;
use rigel_engine::single::SendGuard;

use crate::eval::{Decision, SendContext};
use crate::model::Policy;
use crate::reads::ContentRead;

/// Strip credentials, query and fragment from a URL for logs and audit.
pub fn redact_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => url.split(['?', '#']).next().unwrap_or("").to_owned(),
    }
}

/// One guard decision, kept for audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    /// HTTP method.
    pub method: String,
    /// URL without credentials or query.
    pub url: String,
    /// `allow`, `allow (approved)`, `confirm <rule>` or `deny <rule>`.
    pub decision: String,
    /// The reason, for non-allow decisions.
    pub reason: Option<String>,
    /// Why a send whose method is not a read method was allowed as a read under a
    /// `read_only` rule: `graphql:query`, `sql:select:<api>` or `policy:<level>/<id>`.
    pub read_as: Option<String>,
}

/// Enforces a [`Policy`] on every send the engine makes, redirect hops
/// included, and records each decision.
#[derive(Debug)]
pub struct PolicyGuard {
    policy: Arc<Policy>,
    environment: Option<String>,
    collection: Option<String>,
    approve_confirmations: bool,
    log: Arc<Mutex<Vec<AuditEntry>>>,
}

impl PolicyGuard {
    /// A guard for a run in `environment` of `collection`.
    pub fn new(
        policy: Arc<Policy>,
        environment: Option<String>,
        collection: Option<String>,
    ) -> Self {
        PolicyGuard {
            policy,
            environment,
            collection,
            approve_confirmations: false,
            log: Arc::default(),
        }
    }

    /// Treat `Confirm` decisions as approved (a human said yes up front).
    pub fn approving_confirmations(mut self, yes: bool) -> Self {
        self.approve_confirmations = yes;
        self
    }

    /// Everything decided so far.
    pub fn audit(&self) -> Vec<AuditEntry> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Sends that were refused (denied, or needed confirmation that was not given).
    pub fn denials(&self) -> Vec<AuditEntry> {
        self.audit()
            .into_iter()
            .filter(|e| e.decision.starts_with("deny") || e.decision.starts_with("confirm"))
            .collect()
    }
}

/// The resolve-time half of the guard: judges the addresses a host name
/// really resolves to, so `no_private_networks` and `deny_cidrs` also hold
/// for a public-looking name that points at an internal address.
#[derive(Debug)]
struct PolicyAddressFilter {
    policy: Arc<Policy>,
    environment: Option<String>,
    collection: Option<String>,
    method: String,
    log: Arc<Mutex<Vec<AuditEntry>>>,
}

impl AddressFilter for PolicyAddressFilter {
    fn check(&self, host: &str, ip: IpAddr) -> Result<(), String> {
        let mut ctx = SendContext::for_host(&self.method, Some(host));
        ctx.url = host;
        ctx.environment = self.environment.as_deref();
        ctx.collection = self.collection.as_deref();
        match self.policy.evaluate_resolved(&ctx, ip) {
            Decision::Allow => Ok(()),
            d => {
                let reason = match &d {
                    Decision::Confirm(r) | Decision::Deny(r) => r.to_string(),
                    Decision::Allow => String::new(),
                };
                self.log
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(AuditEntry {
                        method: self.method.to_ascii_uppercase(),
                        url: host.to_owned(),
                        decision: "deny (resolved address)".into(),
                        reason: Some(reason.clone()),
                        read_as: None,
                    });
                Err(reason)
            }
        }
    }
}

impl SendGuard for PolicyGuard {
    fn address_filter(&self, method: &str) -> Option<Arc<dyn AddressFilter>> {
        // Cheap to skip when no rule has an address-level effect.
        if !self.policy.restricts_addresses() {
            return None;
        }
        Some(Arc::new(PolicyAddressFilter {
            policy: self.policy.clone(),
            environment: self.environment.clone(),
            collection: self.collection.clone(),
            method: method.to_owned(),
            log: self.log.clone(),
        }))
    }

    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        self.decide(method, method, url)
    }

    fn check_request(
        &self,
        method: &str,
        url: &str,
        headers: &[rigel_script::Header],
        body: Option<&[u8]>,
    ) -> Result<(), String> {
        // Content matters only to a `read_only` rule, for a method it does not allow.
        let content = if self.policy.has_read_only()
            && !matches!(
                method.to_ascii_uppercase().as_str(),
                "GET" | "HEAD" | "OPTIONS"
            ) {
            let h: Vec<(&str, &str)> = headers
                .iter()
                .map(|h| (h.key.as_str(), h.value.as_str()))
                .collect();
            crate::reads::classify_http(method, url, &h, body)
        } else {
            ContentRead::NotInspected
        };
        self.decide_full(method, method, url, true, content)
    }

    fn check_token(&self, url: &str) -> Result<(), String> {
        // Method rules are about writes to the API; a token request is not one.
        self.decide("GET", "POST (oauth token)", url)
    }

    fn check_op(&self, op: &str, target: &str) -> Result<(), String> {
        if op == "connect" {
            // Opening a database or broker connection: host rules apply, method rules
            // (`read_only`) do not; writes are governed by the connection's own settings.
            return self.decide("GET", "CONNECT", target);
        }
        if op == "connect-insecure" {
            // The same connection with TLS certificate checks turned off (`rigel grpc
            // --insecure`, `rigel ws -k`, a desktop window's insecure option), so
            // `forbid_insecure_tls` applies as it does to `verify_tls = false` (RIGEL-AUDIT-098).
            return self.decide_tls("GET", "CONNECT (INSECURE TLS)", target, false);
        }
        if op == "introspect" {
            // A GraphQL schema fetch reads; it is a POST on the wire only by protocol.
            return self.decide("GET", "POST (GRAPHQL INTROSPECTION)", target);
        }
        let legacy = rigel_engine::single::legacy_op_name(op);
        self.decide(&legacy, &legacy, target)
    }
}

impl PolicyGuard {
    /// Evaluate a send as `method`, recording it in the audit log as `shown`.
    fn decide(&self, method: &str, shown: &str, url: &str) -> Result<(), String> {
        self.decide_tls(method, shown, url, true)
    }

    /// [`Self::decide`] for a send whose TLS certificates are checked only when `verify_tls`.
    fn decide_tls(
        &self,
        method: &str,
        shown: &str,
        url: &str,
        verify_tls: bool,
    ) -> Result<(), String> {
        self.decide_full(method, shown, url, verify_tls, ContentRead::NotInspected)
    }

    /// [`Self::decide_tls`] with what the request's content says about it only reading.
    fn decide_full(
        &self,
        method: &str,
        shown: &str,
        url: &str,
        verify_tls: bool,
        content: ContentRead,
    ) -> Result<(), String> {
        let mut ctx = SendContext::new(method, url);
        ctx.verify_tls = verify_tls;
        ctx.environment = self.environment.as_deref();
        ctx.collection = self.collection.as_deref();
        ctx.content = content;
        let (decision, read_as) = self.policy.evaluate_send_explained(&ctx);
        let (result, label, reason) = match &decision {
            Decision::Allow => (Ok(()), decision.label(), None),
            Decision::Confirm(r) if self.approve_confirmations => {
                (Ok(()), "allow (approved)".to_owned(), Some(r.to_string()))
            }
            Decision::Confirm(r) => (
                Err(format!(
                    "{r}; confirmation was not granted (re-run with --policy-approve)"
                )),
                decision.label(),
                Some(r.to_string()),
            ),
            Decision::Deny(r) => (Err(r.to_string()), decision.label(), Some(r.to_string())),
        };
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(AuditEntry {
                method: shown.to_ascii_uppercase(),
                url: redact_url(url),
                decision: label,
                reason,
                read_as,
            });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Level;

    fn guard(body: &str, env: Option<&str>) -> PolicyGuard {
        PolicyGuard::new(
            Arc::new(Policy::parse(&format!("version = 1\n{body}"), Level::Org).unwrap()),
            env.map(str::to_owned),
            None,
        )
    }

    /// RIGEL-AUDIT-071: a token request is held to host rules but is not a write.
    #[test]
    fn token_requests_follow_host_rules_not_method_rules() {
        let g = guard(
            "[[rule]]\nid=\"ro\"\nenvs=[\"prod\"]\nread_only=true\n\
             [[rule]]\nid=\"h\"\ndeny_hosts=[\"evil.com\"]",
            Some("prod"),
        );
        assert!(g.check("POST", "https://idp.example/token").is_err());
        assert!(g.check_token("https://idp.example/token").is_ok());
        let e = g.check_token("https://evil.com/token").unwrap_err();
        assert!(e.contains("[rule org/h]"), "{e}");
        let log = g.audit();
        assert_eq!(log[1].method, "POST (OAUTH TOKEN)");
        assert!(log[2].decision.starts_with("deny"), "{:?}", log[2]);
    }

    /// RIGEL-AUDIT-018: opening a database or broker connection is held to host rules, and a
    /// read-only environment does not refuse it (writes have their own rule).
    #[test]
    fn connections_follow_host_rules_not_method_rules() {
        let g = guard(
            "[[rule]]\nid=\"ro\"\nenvs=[\"prod\"]\nread_only=true\n\
             [[rule]]\nid=\"h\"\ndeny_hosts=[\"evil.com\"]",
            Some("prod"),
        );
        assert!(g.check_op("connect", "tcp://db.internal:5432/").is_ok());
        let e = g.check_op("connect", "tcp://evil.com:5432/").unwrap_err();
        assert!(e.contains("[rule org/h]"), "{e}");
        assert_eq!(g.audit()[0].method, "CONNECT");
        // Other operations keep their legacy names and method rules.
        assert!(g.check_op("publish", "kafka://ok:9092/").is_err());
    }

    /// RIGEL-AUDIT-098: a connection with certificate checks off is held to
    /// `forbid_insecure_tls`; a checked one, and an unchecked one without the rule, pass.
    #[test]
    fn insecure_connections_follow_forbid_insecure_tls() {
        let g = guard("[[rule]]\nid=\"tls\"\nforbid_insecure_tls=true", None);
        assert!(g.check_op("connect", "grpcs://api.example:443/").is_ok());
        let e = g
            .check_op("connect-insecure", "grpcs://api.example:443/")
            .unwrap_err();
        assert!(e.contains("verify_tls = false is forbidden"), "{e}");
        assert_eq!(g.audit()[1].method, "CONNECT (INSECURE TLS)");
        let open = guard("[[rule]]\nid=\"h\"\ndeny_hosts=[\"evil.com\"]", None);
        assert!(
            open.check_op("connect-insecure", "wss://ok.example:443/")
                .is_ok()
        );
        assert!(
            open.check_op("connect-insecure", "wss://evil.com:443/")
                .is_err()
        );
    }

    /// RIGEL-AUDIT-083: a GraphQL schema fetch is held to host rules, not `read_only`.
    #[test]
    fn introspection_follows_host_rules_not_method_rules() {
        let g = guard(
            "[[rule]]\nid=\"ro\"\nread_only=true\n[[rule]]\nid=\"h\"\ndeny_hosts=[\"evil.com\"]",
            None,
        );
        assert!(
            g.check_op("introspect", "https://api.example/graphql")
                .is_ok()
        );
        assert!(
            g.check_op("introspect", "https://evil.com/graphql")
                .is_err()
        );
        assert_eq!(g.audit()[0].method, "POST (GRAPHQL INTROSPECTION)");
    }

    #[test]
    fn allows_denies_and_records() {
        let g = guard("[[rule]]\nid=\"r\"\ndeny_hosts=[\"evil.com\"]", None);
        assert!(g.check("GET", "https://ok.example/").is_ok());
        let e = g
            .check("GET", "https://evil.com/p?token=secret")
            .unwrap_err();
        assert!(e.contains("[rule org/r]"), "{e}");
        let log = g.audit();
        assert_eq!(log.len(), 2);
        assert_eq!(log[1].url, "https://evil.com/p");
        assert!(!log[1].url.contains("secret"));
        assert_eq!(g.denials().len(), 1);
    }

    #[test]
    fn confirm_needs_approval() {
        let body = "[[rule]]\nid=\"c\"\nenvs=[\"prod\"]\nconfirm=true";
        let g = guard(body, Some("prod"));
        assert!(
            g.check("POST", "https://h/")
                .unwrap_err()
                .contains("--policy-approve")
        );
        let g = guard(body, Some("prod")).approving_confirmations(true);
        assert!(g.check("POST", "https://h/").is_ok());
        assert_eq!(g.audit()[0].decision, "allow (approved)");
        assert!(g.denials().is_empty());
    }

    #[test]
    fn redacts_credentials() {
        assert_eq!(
            redact_url("https://u:p@h.example/a?k=v#f"),
            "https://h.example/a"
        );
        assert_eq!(redact_url("nope?x=1"), "nope");
    }
}
