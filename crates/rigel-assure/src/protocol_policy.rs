//! The governance policy (`rigel-policy`) of a protocol run, shared by the CLI and the
//! desktop app: the same preflight, the same per-send guard and the same refusal wording.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rigel_model::{Collection, Environment};
use rigel_policy::{AuditEntry, Finding, Location, Policy, PolicyGuard, RunContext, Severity};

use crate::protocol::PolicyHook;

/// Enforces one governance policy on a protocol run and remembers the guards it handed out.
pub struct GovernanceHook {
    policy: Arc<Policy>,
    approve: bool,
    hint: String,
    guards: Mutex<Vec<Arc<PolicyGuard>>>,
}

impl GovernanceHook {
    /// A hook for `policy`. `approve` answers every "needs confirmation" decision with yes;
    /// `hint` is appended to a refusal that only needs a confirmation (how to give it).
    pub fn new(policy: Arc<Policy>, approve: bool, hint: impl Into<String>) -> Self {
        Self {
            policy,
            approve,
            hint: hint.into(),
            guards: Mutex::new(Vec::new()),
        }
    }

    /// Every send the policy refused so far, over all guards of the run.
    pub fn denials(&self) -> Vec<AuditEntry> {
        let guards = self.guards.lock().map(|g| g.clone()).unwrap_or_default();
        guards.iter().flat_map(|g| g.denials()).collect()
    }
}

fn describe(f: &Finding) -> String {
    let what = match f.severity {
        Severity::Deny => "blocked",
        Severity::Confirm => "needs confirmation",
    };
    format!("{what}: {}", f.reason)
}

impl PolicyHook for GovernanceHook {
    fn preflight(&self, c: &Collection, env: Option<&Environment>) -> Result<(), String> {
        let ctx = RunContext {
            environment: env.map(|e| e.name.as_str()),
            collection: Some(&c.meta.name),
            location: Location::Local,
            requests: rigel_policy::run_facts(c, env, &BTreeMap::new()),
        };
        let findings = self.policy.run_findings(&ctx);
        let blocked: Vec<&Finding> = findings
            .iter()
            .filter(|f| f.severity == Severity::Deny || !self.approve)
            .collect();
        if blocked.is_empty() {
            return Ok(());
        }
        let mut msg = String::from("policy refused this run");
        for f in blocked {
            msg.push_str("\n  ");
            if let Some(r) = &f.request {
                msg.push_str(r);
                msg.push_str(": ");
            }
            msg.push_str(&describe(f));
        }
        if findings.iter().all(|f| f.severity == Severity::Confirm) && !self.hint.is_empty() {
            msg.push_str("\n  ");
            msg.push_str(&self.hint);
        }
        Err(msg)
    }

    fn guard(
        &self,
        c: &Collection,
        env: Option<&Environment>,
    ) -> Arc<dyn rigel_engine::single::SendGuard> {
        let g = Arc::new(
            PolicyGuard::new(
                self.policy.clone(),
                env.map(|e| e.name.clone()),
                Some(c.meta.name.clone()),
            )
            .approving_confirmations(self.approve),
        );
        if let Ok(mut all) = self.guards.lock() {
            all.push(g.clone());
        }
        g
    }
}
