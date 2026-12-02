//! The engine's `SendGuard`, backed by a [`Policy`].

use std::sync::{Arc, Mutex};

use rigel_engine::single::SendGuard;

use crate::eval::{Decision, SendContext};
use crate::model::Policy;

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
}

/// Enforces a [`Policy`] on every send the engine makes, redirect hops
/// included, and records each decision.
#[derive(Debug)]
pub struct PolicyGuard {
    policy: Arc<Policy>,
    environment: Option<String>,
    collection: Option<String>,
    approve_confirmations: bool,
    log: Mutex<Vec<AuditEntry>>,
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
            log: Mutex::new(Vec::new()),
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

impl SendGuard for PolicyGuard {
    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        let mut ctx = SendContext::new(method, url);
        ctx.environment = self.environment.as_deref();
        ctx.collection = self.collection.as_deref();
        let decision = self.policy.evaluate_send(&ctx);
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
                method: method.to_ascii_uppercase(),
                url: redact_url(url),
                decision: label,
                reason,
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
