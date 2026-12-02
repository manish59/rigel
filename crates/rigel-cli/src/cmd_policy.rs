//! Governance: `--policy` on `rigel run`, `rigel policy check` and `rigel policy explain`.
//! The rules live in `rigel-policy`; see `docs/policy.md`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use rigel_model::{Collection, Environment, Folder, Item, ProxyMode, RequestItem};
use rigel_policy::{
    Finding, Level, Location, Policy, PolicyGuard, RequestFacts, RunContext, Severity,
};
use serde::Serialize;

use crate::json_out;

/// A run refused by policy. Maps to exit code 4 (configuration).
#[derive(Debug)]
pub struct PolicyViolation(pub String);

impl fmt::Display for PolicyViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PolicyViolation {}

/// Policy options shared by `run` and `policy explain`.
#[derive(Args, Clone, Default)]
pub struct PolicyOpts {
    /// Enforce this policy file (repeatable). `RIGEL_POLICY` may list files
    /// separated like `PATH`. Files merge; later ones only add restrictions.
    #[arg(long = "policy", value_name = "FILE")]
    pub policy: Vec<PathBuf>,
    /// Also read the collection's own `.rigel/policy.toml` (it can only
    /// restrict). Same as `RIGEL_TRUST_POLICY_FILES=1`; a policy with
    /// `[discovery] collection_policy = false` still forbids it.
    #[arg(long = "trust-policy-files")]
    pub trust_policy_files: bool,
    /// Approve sends that a policy marks "needs confirmation".
    #[arg(long = "policy-approve")]
    pub policy_approve: bool,
}

/// `rigel policy ...`.
#[derive(Args)]
pub struct PolicyArgs {
    #[command(subcommand)]
    command: PolicyCommand,
}

#[derive(Subcommand)]
enum PolicyCommand {
    /// Validate a policy file.
    Check {
        /// Policy file.
        file: PathBuf,
    },
    /// Show what a collection run would be blocked by.
    Explain {
        /// Collection directory.
        collection: PathBuf,
        /// Environment name (from `environments/`).
        #[arg(long = "env", short = 'e')]
        env: Option<String>,
        /// Where the run would execute: `local` or `runner:<label>`.
        #[arg(long, default_value = "local")]
        location: String,
        #[command(flatten)]
        opts: PolicyOpts,
    },
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
}

/// Load the explicit policies (flags and `RIGEL_POLICY`) and, when trusted,
/// the collection's own file. `None` when no policy applies.
pub fn load(opts: &PolicyOpts, collection_dir: &Path) -> Result<Option<Policy>> {
    let mut files = opts.policy.clone();
    if let Some(v) = std::env::var_os("RIGEL_POLICY") {
        files.extend(std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()));
    }
    let mut parts = Vec::new();
    for f in &files {
        parts.push(rigel_policy::load_file(f, Level::Org)?);
    }
    let explicit = Policy::merge(parts.clone());
    let discovered = collection_dir.join(".rigel").join("policy.toml");
    if discovered.is_file() {
        let wanted = opts.trust_policy_files
            || env_flag("RIGEL_TRUST_POLICY_FILES")
            || explicit.collection_policy() == Some(true);
        if explicit.collection_policy() == Some(false) {
            eprintln!(
                "policy: ignoring {} (forbidden by [discovery] collection_policy = false)",
                discovered.display()
            );
        } else if wanted {
            parts.push(rigel_policy::load_file(&discovered, Level::Local)?);
        } else {
            eprintln!(
                "policy: ignoring {} (not trusted; pass --trust-policy-files to apply it)",
                discovered.display()
            );
        }
    }
    let merged = Policy::merge(parts);
    Ok((!files.is_empty() || !merged.is_empty()).then_some(merged))
}

fn substitute(text: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = text.to_owned();
    for _ in 0..5 {
        if !out.contains("{{") {
            break;
        }
        let mut next = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find("{{") {
            next.push_str(&rest[..i]);
            let tail = &rest[i + 2..];
            match tail.find("}}") {
                Some(j) => {
                    let key = tail[..j].trim();
                    match vars.get(key) {
                        Some(v) => next.push_str(v),
                        None => {
                            next.push_str("{{");
                            next.push_str(&tail[..j]);
                            next.push_str("}}");
                        }
                    }
                    rest = &tail[j + 2..];
                }
                None => {
                    next.push_str(&rest[i..]);
                    rest = "";
                }
            }
        }
        next.push_str(rest);
        if next == out {
            break;
        }
        out = next;
    }
    out
}

fn collect<'a>(
    folder: &'a Folder,
    stack: &mut Vec<&'a Folder>,
    out: &mut Vec<(Vec<&'a Folder>, &'a RequestItem)>,
) {
    stack.push(folder);
    for item in &folder.items {
        match item {
            Item::Folder(f) => collect(f, stack, out),
            Item::Request(r) => out.push((stack.clone(), r)),
        }
    }
    stack.pop();
}

/// What a run of `collection` would send, with `{{variables}}` resolved where
/// the collection, the environment and `overrides` define them.
pub fn run_facts(
    collection: &Collection,
    env: Option<&Environment>,
    overrides: &BTreeMap<String, String>,
) -> Vec<RequestFacts> {
    let mut vars = BTreeMap::new();
    for v in collection
        .meta
        .variables
        .iter()
        .filter(|v| v.enabled && !v.secret)
    {
        vars.insert(v.key.clone(), v.value.clone());
    }
    if let Some(e) = env {
        for v in e.variables.iter().filter(|v| v.enabled && !v.secret) {
            vars.insert(v.key.clone(), v.value.clone());
        }
    }
    vars.extend(overrides.iter().map(|(k, v)| (k.clone(), v.clone())));
    let collection_proxy = collection
        .meta
        .network
        .as_ref()
        .is_some_and(|n| n.proxy.mode == ProxyMode::Custom);
    let mut items = Vec::new();
    collect(&collection.root, &mut Vec::new(), &mut items);
    items
        .into_iter()
        .map(|(ancestors, item)| {
            let r = &item.request;
            let auth = Collection::effective_auth(&ancestors, r);
            RequestFacts {
                name: item.path.clone(),
                method: r.method.clone(),
                url: substitute(&r.url, &vars),
                timeout_ms: r.settings.timeout_ms,
                verify_tls: r.settings.verify_tls,
                request_proxy: collection_proxy
                    || r.settings
                        .network
                        .as_ref()
                        .is_some_and(|n| n.proxy.mode == ProxyMode::Custom),
                has_auth: !matches!(auth, rigel_model::Auth::None | rigel_model::Auth::Inherit),
            }
        })
        .collect()
}

fn describe(f: &Finding) -> String {
    let what = match f.severity {
        Severity::Deny => "blocked",
        Severity::Confirm => "needs confirmation",
    };
    format!("{what}: {}", f.reason)
}

/// Check the whole run before sending anything. `Err` carries every finding.
pub fn preflight(policy: &Policy, ctx: &RunContext<'_>, approve: bool) -> Result<()> {
    let findings = policy.run_findings(ctx);
    let blocked: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.severity == Severity::Deny || !approve)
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
    if findings.iter().all(|f| f.severity == Severity::Confirm) {
        msg.push_str("\n  (re-run with --policy-approve to confirm)");
    }
    Err(PolicyViolation(msg).into())
}

/// Parse `local` or `runner:<label>`.
pub fn parse_location(s: &str) -> Result<Location> {
    match s.strip_prefix("runner:") {
        _ if s == "local" => Ok(Location::Local),
        Some(l) if !l.is_empty() => Ok(Location::Runner(l.to_owned())),
        _ => bail!("--location must be `local` or `runner:<label>`"),
    }
}

/// A guard that enforces `policy` on every send of a run.
pub fn guard(
    policy: &Arc<Policy>,
    env: Option<&str>,
    collection: &str,
    approve: bool,
) -> Arc<PolicyGuard> {
    Arc::new(
        PolicyGuard::new(
            policy.clone(),
            env.map(str::to_owned),
            Some(collection.to_owned()),
        )
        .approving_confirmations(approve),
    )
}

#[derive(Serialize)]
struct CheckOut {
    file: String,
    rules: Vec<String>,
}

#[derive(Serialize)]
struct ExplainRow {
    request: Option<String>,
    severity: &'static str,
    rule: String,
    message: String,
}

#[derive(Serialize)]
struct ExplainOut {
    collection: String,
    environment: Option<String>,
    blocked: usize,
    needs_confirmation: usize,
    findings: Vec<ExplainRow>,
    obligations: Vec<String>,
}

/// Dispatch `rigel policy ...`; `Ok(false)` means something would be blocked.
pub fn run(args: PolicyArgs, json: bool) -> Result<bool> {
    match args.command {
        PolicyCommand::Check { file } => {
            let p = rigel_policy::load_file(&file, Level::Org)?;
            let ids: Vec<String> = p.rules().iter().map(|r| r.id.clone()).collect();
            if json {
                json_out::emit(
                    "policy",
                    true,
                    &CheckOut {
                        file: file.display().to_string(),
                        rules: ids,
                    },
                    &[],
                );
            } else {
                println!("{}: ok ({} rule(s))", file.display(), ids.len());
            }
            Ok(true)
        }
        PolicyCommand::Explain {
            collection: dir,
            env,
            location,
            opts,
        } => {
            let collection = rigel_model::fs::load_collection(&dir)
                .with_context(|| format!("loading {}", dir.display()))?;
            let environment = match &env {
                None => None,
                Some(n) => Some(
                    collection
                        .environment(n)
                        .with_context(|| format!("no environment named {n:?}"))?
                        .clone(),
                ),
            };
            let policy = load(&opts, &dir)?.unwrap_or_default();
            let facts = run_facts(&collection, environment.as_ref(), &BTreeMap::new());
            let ctx = RunContext {
                environment: environment.as_ref().map(|e| e.name.as_str()),
                collection: Some(&collection.meta.name),
                location: parse_location(&location)?,
                requests: facts,
            };
            let findings = policy.run_findings(&ctx);
            let blocked = findings
                .iter()
                .filter(|f| f.severity == Severity::Deny)
                .count();
            let confirm = findings.len() - blocked;
            let ob = policy.obligations(ctx.environment, ctx.collection);
            let limits = policy.limits(ctx.environment, ctx.collection);
            if json {
                let rows = findings
                    .iter()
                    .map(|f| ExplainRow {
                        request: f.request.clone(),
                        severity: if f.severity == Severity::Deny {
                            "deny"
                        } else {
                            "confirm"
                        },
                        rule: f.reason.rule.clone(),
                        message: f.reason.message.clone(),
                    })
                    .collect();
                json_out::emit(
                    "policy",
                    blocked == 0,
                    &ExplainOut {
                        collection: collection.meta.name.clone(),
                        environment: env.clone(),
                        blocked,
                        needs_confirmation: confirm,
                        findings: rows,
                        obligations: ob.rules.clone(),
                    },
                    &[],
                );
            } else {
                println!(
                    "{} / {}: {} request(s), {} rule(s)",
                    collection.meta.name,
                    env.as_deref().unwrap_or("(no environment)"),
                    ctx.requests.len(),
                    policy.rules().len()
                );
                for f in &findings {
                    println!(
                        "  {} {}{}",
                        if f.severity == Severity::Deny {
                            "BLOCK"
                        } else {
                            "CONFIRM"
                        },
                        f.request
                            .as_deref()
                            .map(|r| format!("{r}: "))
                            .unwrap_or_default(),
                        f.reason
                    );
                }
                if findings.is_empty() {
                    println!("  nothing would be blocked");
                }
                if let Some(t) = limits.max_timeout_ms {
                    println!("  limit: request timeout at most {t} ms");
                }
                if let Some(b) = limits.max_response_bytes {
                    println!("  limit: response body at most {b} bytes");
                }
                if ob.openapi_validation {
                    println!("  obligation: validate responses against the OpenAPI spec");
                }
                if ob.breaking_change_gate {
                    println!("  obligation: pass the breaking-change gate before the run");
                }
                println!("  {blocked} blocked, {confirm} needing confirmation");
                println!(
                    "  note: hosts that depend on unresolved {{{{variables}}}} are checked when sent"
                );
            }
            Ok(blocked == 0)
        }
    }
}
