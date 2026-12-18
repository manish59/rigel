//! Governance policies for Rigel, shared by the CLI, the MCP server, runners
//! and the team server.
//!
//! A policy is a versioned TOML file of rules ([`PolicyFile`]). Policies of
//! different [`Level`]s merge so that a lower level can only restrict further
//! ([`Policy::merge`]). A [`Policy`] answers [`Policy::evaluate_send`],
//! [`Policy::evaluate_run`], [`Policy::evaluate_export`] and
//! [`Policy::evaluate_plugin`] with a [`Decision`] whose [`Reason`] names the
//! rule that decided. [`PolicyGuard`] plugs a policy into the engine's
//! per-send, per-redirect-hop `SendGuard`.

mod eval;
mod facts;
mod guard;
mod matching;
mod model;
mod reads;

pub use eval::{
    Decision, ExportContext, ExportKind, Finding, Limits, Location, Obligations, PluginContext,
    Reason, RequestFacts, RunContext, SendContext, Severity, decide,
};
pub use facts::{Loaded, PolicySource, content_of, load_effective, run_facts};
pub use guard::{AuditEntry, PolicyGuard, redact_url};
pub use matching::{
    Cidr, HostEntry, Target, TargetHost, glob_match, is_private_ip, is_private_name, normalize_ip,
    normalize_name,
};
pub use model::{
    DiscoverySpec, ExecutionSpec, Level, POLICY_VERSION, PluginsSpec, Policy, PolicyError,
    PolicyFile, ReadRequest, ReadRequestSpec, Rule, RuleSpec, UpdateValue,
};
pub use reads::{
    ContentRead, MAX_CLASSIFIED_BODY, classify_http, classify_model, classify_model_with,
};

use std::path::Path;

/// Read, validate and compile a policy file at `level`.
pub fn load_file(path: &Path, level: Level) -> Result<Policy, PolicyError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| PolicyError::Parse(format!("cannot read {}: {e}", path.display())))?;
    Policy::parse(&text, level).map_err(|e| match e {
        PolicyError::Parse(m) => PolicyError::Parse(format!("{}: {m}", path.display())),
        PolicyError::Invalid(m) => PolicyError::Invalid(format!("{}: {m}", path.display())),
        other => other,
    })
}
