//! Policy for a protocol run started by an agent: the MCP agent policy (host allow-lists,
//! production rules) on every send, plus the governance policy (`rigel-policy`) the CLI
//! loads for `rigel protocol run`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rigel_assure::protocol::PolicyHook;
use rigel_engine::net::AddressFilter;
use rigel_engine::single::SendGuard;
use rigel_model::{Collection, Environment};
use rigel_policy::{Level, Location, Policy, PolicyGuard, RunContext, Severity};

use crate::policy::EffectivePolicy;
use crate::server::McpGuard;

/// Load the governance policy of `project`: the files in `RIGEL_POLICY` (separated like
/// `PATH`) and, when `RIGEL_TRUST_POLICY_FILES` is set and no loaded policy forbids it, the
/// project's own `.rigel/policy.toml`. `None` when no policy applies.
pub fn load_governance(project: &Path) -> Result<Option<Policy>, String> {
    let mut files = Vec::new();
    if let Some(v) = std::env::var_os("RIGEL_POLICY") {
        files.extend(std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()));
    }
    let mut parts = Vec::new();
    for f in &files {
        parts.push(rigel_policy::load_file(f, Level::Org).map_err(|e| e.to_string())?);
    }
    let explicit = Policy::merge(parts.clone());
    let own = project.join(".rigel").join("policy.toml");
    // As `rigel run` decides (cmd_policy::load): the flag, or an explicit policy that asks
    // for project policy files; an explicit policy that forbids them wins.
    let trusted = std::env::var("RIGEL_TRUST_POLICY_FILES")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
        || explicit.collection_policy() == Some(true);
    if own.is_file() && explicit.collection_policy() != Some(false) && trusted {
        parts.push(rigel_policy::load_file(&own, Level::Local).map_err(|e| e.to_string())?);
    }
    let merged = Policy::merge(parts);
    Ok((!files.is_empty() || !merged.is_empty()).then_some(merged))
}

/// The hook handed to `run_protocol`.
pub(crate) struct AgentProtocolPolicy {
    agent: EffectivePolicy,
    governance: Option<Arc<Policy>>,
    mcp_guards: Mutex<Vec<Arc<McpGuard>>>,
    gov_guards: Mutex<Vec<Arc<PolicyGuard>>>,
}

impl AgentProtocolPolicy {
    /// A hook enforcing `agent` and, when given, `governance`.
    pub(crate) fn new(agent: EffectivePolicy, governance: Option<Policy>) -> Self {
        Self {
            agent,
            governance: governance.map(Arc::new),
            mcp_guards: Mutex::default(),
            gov_guards: Mutex::default(),
        }
    }

    /// Every send that a guard refused, as one line each.
    pub(crate) fn refusals(&self) -> Vec<String> {
        let mut out = Vec::new();
        for g in self
            .mcp_guards
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
        {
            out.extend(g.denials.lock().map(|d| d.clone()).unwrap_or_default());
        }
        for g in self
            .gov_guards
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
        {
            out.extend(g.denials().into_iter().map(|d| {
                format!(
                    "{} {}: {}",
                    d.method,
                    d.url,
                    d.reason.as_deref().unwrap_or(&d.decision)
                )
            }));
        }
        out
    }
}

/// Refuse a run the governance policy refuses up front, as `rigel run` does: a deny, or a
/// confirm rule an agent cannot answer (RIGEL-AUDIT-101).
pub(crate) fn preflight(
    policy: &Policy,
    c: &Collection,
    env: Option<&Environment>,
) -> Result<(), String> {
    refuse_findings(
        policy,
        env.map(|e| e.name.as_str()),
        &c.meta.name,
        rigel_policy::run_facts(c, env, &Default::default()),
    )
}

/// [`preflight`] for the requests `requests` (one request sent on its own, with its real
/// facts: resolved URL, timeout, proxy, auth).
pub(crate) fn refuse_findings(
    policy: &Policy,
    env: Option<&str>,
    collection: &str,
    requests: Vec<rigel_policy::RequestFacts>,
) -> Result<(), String> {
    let ctx = RunContext {
        environment: env,
        collection: Some(collection),
        location: Location::Local,
        requests,
    };
    let findings = policy.run_findings(&ctx);
    if findings.is_empty() {
        return Ok(());
    }
    let mut msg = String::from("policy refused this run");
    for f in &findings {
        msg.push_str("\n  ");
        if let Some(r) = &f.request {
            msg.push_str(r);
            msg.push_str(": ");
        }
        msg.push_str(match f.severity {
            Severity::Deny => "blocked: ",
            Severity::Confirm => "needs confirmation: ",
        });
        msg.push_str(&f.reason.to_string());
    }
    if findings.iter().all(|f| f.severity == Severity::Confirm) {
        msg.push_str(
            "\n  (an agent cannot confirm this: run it yourself with `--policy-approve`, e.g. `rigel run` or `rigel protocol run`)",
        );
    }
    Err(msg)
}

impl PolicyHook for AgentProtocolPolicy {
    fn preflight(&self, c: &Collection, env: Option<&Environment>) -> Result<(), String> {
        match &self.governance {
            Some(policy) => preflight(policy, c, env),
            None => Ok(()),
        }
    }

    fn guard(&self, c: &Collection, env: Option<&Environment>) -> Arc<dyn SendGuard> {
        let env_name = env.map(|e| e.name.clone());
        let mcp = Arc::new(McpGuard {
            policy: self.agent.clone(),
            env: env_name.clone(),
            approved: BTreeSet::new(),
            // The person approved this protocol run in the chat (run_protocol).
            scope: Mutex::new(crate::writes::WriteScope::unlimited()),
            denials: Mutex::default(),
            // A protocol run is approved by a person in the chat for its whole scope.
            hosts: None,
        });
        if let Ok(mut g) = self.mcp_guards.lock() {
            g.push(mcp.clone());
        }
        let gov = self.governance.as_ref().map(|p| {
            let g = Arc::new(PolicyGuard::new(
                p.clone(),
                env_name,
                Some(c.meta.name.clone()),
            ));
            if let Ok(mut all) = self.gov_guards.lock() {
                all.push(g.clone());
            }
            g
        });
        Arc::new(Both { mcp, gov })
    }
}

/// `mcp`, then the governance policy when one applies, as one guard: what every agent run and
/// connection uses (RIGEL-AUDIT-101).
pub(crate) fn governed(
    mcp: Arc<McpGuard>,
    governance: Option<Arc<Policy>>,
    env: Option<String>,
    collection: &str,
) -> Arc<dyn SendGuard> {
    let gov = governance.map(|p| Arc::new(PolicyGuard::new(p, env, Some(collection.to_owned()))));
    Arc::new(Both { mcp, gov })
}

/// The agent guard, then the governance guard.
#[derive(Debug)]
struct Both {
    mcp: Arc<McpGuard>,
    gov: Option<Arc<PolicyGuard>>,
}

impl SendGuard for Both {
    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        self.mcp.check(method, url)?;
        match &self.gov {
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
        self.mcp.check_request(method, url, headers, body)?;
        match &self.gov {
            Some(g) => g.check_request(method, url, headers, body),
            None => Ok(()),
        }
    }

    fn check_op(&self, op: &str, target: &str) -> Result<(), String> {
        self.mcp.check_op(op, target)?;
        // A database write names a connection, not a URL: only the agent guard judges it.
        if op == "db-write" {
            return Ok(());
        }
        match &self.gov {
            Some(g) => g.check_op(op, target),
            None => Ok(()),
        }
    }

    fn check_token(&self, url: &str) -> Result<(), String> {
        self.mcp.check_token(url)?;
        match &self.gov {
            Some(g) => g.check_token(url),
            None => Ok(()),
        }
    }

    fn address_filter(&self, method: &str) -> Option<Arc<dyn AddressFilter>> {
        self.gov.as_ref().and_then(|g| g.address_filter(method))
    }
}
