//! Policy logic for the Safety window: load the effective policy, validate a
//! policy file, explain a run and guard sends. No UI here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rigel_policy::{Level, Loaded, Policy, PolicyGuard, RunContext, Severity};

/// Starter text for a new `.rigel/policy.toml`.
pub const TEMPLATE: &str = "\
version = 1
name = \"Folder policy\"

# A folder policy can only add restrictions to an org policy.
[[rule]]
id = \"no-private-networks\"
description = \"Never reach internal addresses from this project\"
no_private_networks = true

[[rule]]
id = \"confirm-writes-in-prod\"
envs = [\"prod*\"]
methods = [\"POST\", \"PUT\", \"PATCH\", \"DELETE\"]
confirm = true
";

/// Org policy files from `RIGEL_POLICY` (separated like `PATH`).
pub fn org_files() -> Vec<PathBuf> {
    std::env::var_os("RIGEL_POLICY")
        .map(|v| {
            std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Path of the collection's own policy file.
pub fn policy_path(root: &Path) -> PathBuf {
    root.join(".rigel").join("policy.toml")
}

/// The effective policy of a collection: org files plus the collection's own
/// file when the collection is trusted. For display: an invalid collection file is only
/// noted in `sources`; enforce with [`enforced`].
pub fn effective(root: &Path, trusted: bool) -> Result<Loaded, String> {
    rigel_policy::load_effective(root, &org_files(), trusted).map_err(|e| e.to_string())
}

/// [`effective`] for a send or run: `Err` when a policy file that should apply is invalid,
/// so nothing goes out without its rules (RIGEL-AUDIT-007).
pub fn enforced(root: &Path, trusted: bool) -> Result<Loaded, String> {
    let loaded = effective(root, trusted)?;
    loaded.require_valid()?;
    Ok(loaded)
}

/// One rule in the effective policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRow {
    /// `level/id`.
    pub id: String,
    /// `org` or `local`.
    pub level: &'static str,
    /// Free-text note.
    pub description: Option<String>,
}

/// Rows for every rule of `policy`.
pub fn rule_rows(policy: &Policy) -> Vec<RuleRow> {
    policy
        .rules()
        .iter()
        .map(|r| RuleRow {
            id: r.id.clone(),
            level: r.level.as_str(),
            description: r.description.clone(),
        })
        .collect()
}

/// Validate policy text as a collection policy; the rules or the error.
pub fn validate(text: &str) -> Result<Vec<RuleRow>, String> {
    Policy::parse(text, Level::Local)
        .map(|p| rule_rows(&p))
        .map_err(|e| e.to_string())
}

/// One finding of an explained run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingRow {
    /// Request path.
    pub request: Option<String>,
    /// `true` blocks, `false` needs confirmation.
    pub deny: bool,
    /// Rule id.
    pub rule: String,
    /// Why.
    pub message: String,
}

/// What a run of the collection would run into.
#[derive(Debug, Clone, Default)]
pub struct Explain {
    /// Collection name.
    pub collection: String,
    /// Environment the run was explained for.
    pub environment: Option<String>,
    /// Requests that would be sent.
    pub requests: usize,
    /// Rules in the effective policy.
    pub rules: usize,
    /// Everything that blocks or needs confirmation.
    pub findings: Vec<FindingRow>,
    /// Limits and obligations, one line each.
    pub notes: Vec<String>,
}

impl Explain {
    /// Findings that block.
    pub fn blocked(&self) -> usize {
        self.findings.iter().filter(|f| f.deny).count()
    }

    /// Findings that need confirmation.
    pub fn confirm(&self) -> usize {
        self.findings.len() - self.blocked()
    }
}

/// Explain a local run of the collection at `root` in `env` under `policy`.
pub fn explain(root: &Path, env: Option<&str>, policy: &Policy) -> Result<Explain, String> {
    let collection = rigel_model::fs::load_collection(root).map_err(|e| e.to_string())?;
    let environment = match env {
        None => None,
        Some(n) => Some(
            collection
                .environment(n)
                .ok_or_else(|| format!("no environment named {n:?}"))?
                .clone(),
        ),
    };
    let facts = rigel_policy::run_facts(&collection, environment.as_ref(), &BTreeMap::new());
    let env_name = environment.as_ref().map(|e| e.name.clone());
    let ctx = RunContext {
        environment: env_name.as_deref(),
        collection: Some(&collection.meta.name),
        location: rigel_policy::Location::Local,
        requests: facts,
    };
    let findings = policy
        .run_findings(&ctx)
        .into_iter()
        .map(|f| FindingRow {
            request: f.request,
            deny: f.severity == Severity::Deny,
            rule: f.reason.rule,
            message: f.reason.message,
        })
        .collect();
    let limits = policy.limits(ctx.environment, ctx.collection);
    let ob = policy.obligations(ctx.environment, ctx.collection);
    let mut notes = Vec::new();
    if let Some(t) = limits.max_timeout_ms {
        notes.push(format!("Request timeout is capped at {t} ms"));
    }
    if let Some(b) = limits.max_response_bytes {
        notes.push(format!("Response body is capped at {b} bytes"));
    }
    if ob.openapi_validation {
        notes.push("Responses must be validated against the OpenAPI spec".into());
    }
    if ob.breaking_change_gate {
        notes.push("The breaking-change gate must pass before the run".into());
    }
    Ok(Explain {
        collection: collection.meta.name.clone(),
        environment: environment.map(|e| e.name),
        requests: ctx.requests.len(),
        rules: policy.rules().len(),
        findings,
        notes,
    })
}

/// A guard that enforces `policy` on every send (and redirect hop).
pub fn guard(
    policy: Policy,
    env: Option<String>,
    collection: Option<String>,
    approve: bool,
) -> Arc<PolicyGuard> {
    Arc::new(PolicyGuard::new(Arc::new(policy), env, collection).approving_confirmations(approve))
}

/// Give a run (Runs, Runner, Load) the safety a desktop Send has (RIGEL-AUDIT-001): the
/// effective policy as its send guard, which `Hubs::attach_run` also hands to the database
/// and messaging hubs, and, in full trust, the secret-reference resolver. Call after the
/// environment and trust are set and before the hubs attach. A broken organisation policy
/// is an error, so the run does not start.
pub fn apply_run_safety(
    root: &Path,
    collection: &str,
    opts: &mut rigel_engine::RunOptions,
) -> Result<(), String> {
    let full = opts.trust == rigel_engine::Trust::Full;
    let loaded = enforced(root, full)?;
    if !loaded.policy.is_empty() {
        let env = opts.environment.as_ref().map(|e| e.name.clone());
        let g = guard(loaded.policy, env, Some(collection.to_owned()), false);
        opts.guard = Some(g as Arc<dyn rigel_engine::single::SendGuard>);
    }
    if full {
        opts.secret_resolver = super::secrets::resolver()
            .ok()
            .map(|r| r as Arc<dyn rigel_engine::SecretResolver>);
    }
    Ok(())
}

/// One send the guard refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRow {
    /// Method and URL (credentials and query removed).
    pub target: String,
    /// `false` when the send only needs confirmation.
    pub deny: bool,
    /// The rule and message.
    pub reason: String,
}

/// The refused sends recorded by `guard`.
pub fn blocks(guard: &PolicyGuard) -> Vec<BlockRow> {
    guard
        .denials()
        .into_iter()
        .map(|e| BlockRow {
            target: format!("{} {}", e.method, e.url),
            deny: e.decision.starts_with("deny"),
            reason: e.reason.unwrap_or_default(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_engine::single::SendGuard;
    use rigel_policy::{Decision, SendContext};

    /// RIGEL-AUDIT-007: a trusted collection whose `.rigel/policy.toml` does not parse stops
    /// sends and runs instead of going out without its rules.
    #[test]
    fn invalid_collection_policy_stops_sends_and_runs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".rigel")).unwrap();
        std::fs::write(
            policy_path(d.path()),
            "version = 1\n[[rule]]\nid = \"typo\"\ndeny_hostz = [\"*\"]\n",
        )
        .unwrap();
        let e = enforced(d.path(), true).unwrap_err();
        assert!(e.contains("cannot be used"), "{e}");
        let mut opts = rigel_engine::RunOptions {
            trust: rigel_engine::Trust::Full,
            ..Default::default()
        };
        assert!(apply_run_safety(d.path(), "c", &mut opts).is_err());
        // Display still loads it, with the error noted.
        assert!(effective(d.path(), true).unwrap().sources[0].invalid);
        // Untrusted: the file is ignored, not enforced.
        assert!(enforced(d.path(), false).is_ok());
    }

    /// What the policy says about sending `method url` right now.
    fn decide_send(
        policy: &Policy,
        method: &str,
        url: &str,
        env: Option<&str>,
        collection: Option<&str>,
    ) -> Decision {
        let mut ctx = SendContext::preflight(method, url);
        ctx.environment = env;
        ctx.collection = collection;
        policy.evaluate_send(&ctx)
    }

    const DENY_EVIL: &str =
        "version = 1\n[[rule]]\nid = \"no-evil\"\ndeny_hosts = [\"evil.example\"]\n";
    const CONFIRM_WRITES: &str =
        "version = 1\n[[rule]]\nid = \"writes\"\nmethods = [\"POST\"]\nconfirm = true\n";

    fn policy(text: &str) -> Policy {
        Policy::parse(text, Level::Local).unwrap()
    }

    #[test]
    fn template_is_a_valid_policy() {
        assert_eq!(validate(TEMPLATE).unwrap().len(), 2);
    }

    #[test]
    fn invalid_policy_reports_the_problem() {
        assert!(validate("version = 1\n[[rule]]\nid = \"x\"\nbogus = 1\n").is_err());
        assert!(validate("version = 99\n").is_err());
    }

    #[test]
    fn send_is_blocked_by_a_deny_rule_and_allowed_without_it() {
        let p = policy(DENY_EVIL);
        assert!(matches!(
            decide_send(&p, "GET", "https://evil.example/x", None, None),
            Decision::Deny(_)
        ));
        assert_eq!(
            decide_send(&p, "GET", "https://good.example/x", None, None),
            Decision::Allow
        );
    }

    #[test]
    fn guard_denies_records_and_confirmation_can_be_approved() {
        let g = guard(policy(DENY_EVIL), None, None, false);
        assert!(g.check("GET", "https://evil.example/p?token=abc").is_err());
        let b = blocks(&g);
        assert_eq!(b.len(), 1);
        assert!(b[0].deny && !b[0].target.contains("token"), "{b:?}");

        let g = guard(policy(CONFIRM_WRITES), None, None, false);
        assert!(g.check("POST", "https://ok.example/").is_err());
        let b = blocks(&g);
        assert!(!b[0].deny, "{b:?}");
        let g = guard(policy(CONFIRM_WRITES), None, None, true);
        assert!(g.check("POST", "https://ok.example/").is_ok());
        assert!(blocks(&g).is_empty());
    }

    #[test]
    fn explain_lists_blocked_requests() {
        let dir = tempfile::tempdir().unwrap();
        rigel_testkit_free_collection(dir.path());
        let ex = explain(dir.path(), None, &policy(DENY_EVIL)).unwrap();
        assert_eq!(ex.requests, 2);
        assert_eq!(ex.blocked(), 1, "{:?}", ex.findings);
        assert!(ex.findings[0].request.as_deref().unwrap().contains("bad"));
        let ok = explain(dir.path(), None, &Policy::default()).unwrap();
        assert_eq!(ok.blocked() + ok.confirm(), 0);
    }

    /// Two requests: one to a denied host, one to a fine one.
    fn rigel_testkit_free_collection(root: &Path) {
        std::fs::write(root.join("rigel.toml"), "name = \"demo\"\n").unwrap();
        std::fs::write(root.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
        std::fs::write(
            root.join("bad.req.toml"),
            "name = \"bad\"\nmethod = \"GET\"\nurl = \"https://evil.example/x\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("good.req.toml"),
            "name = \"good\"\nmethod = \"GET\"\nurl = \"https://good.example/x\"\n",
        )
        .unwrap();
    }
}
