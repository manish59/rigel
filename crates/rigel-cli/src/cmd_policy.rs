//! Governance: `--policy` on `rigel run`, `rigel policy check` and `rigel policy explain`.
//! The rules live in `rigel-policy`; see `docs/policy.md`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use rigel_policy::{Finding, Level, Location, Policy, PolicyGuard, RunContext, Severity};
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
    #[arg(long = "policy", value_name = "FILE", global = true)]
    pub policy: Vec<PathBuf>,
    /// Also read the collection's own `.rigel/policy.toml` (it can only
    /// restrict). Same as `RIGEL_TRUST_POLICY_FILES=1`; a policy with
    /// `[discovery] collection_policy = false` still forbids it.
    #[arg(long = "trust-policy-files", global = true)]
    pub trust_policy_files: bool,
    /// Approve sends that a policy marks "needs confirmation".
    #[arg(long = "policy-approve", global = true)]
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

pub use rigel_policy::run_facts;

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

/// Apply the governance policy to a direct broker command before it connects
/// (`rigel mqtt|amqp|nats|kafka|redis|sqs|sns|pubsub|servicebus`, RIGEL-AUDIT-093), as
/// `rigel run` applies it to a connection: every host goes through the host rules, and when
/// a rule sets `no_private_networks` or `deny_cidrs` the resolved addresses go through the
/// address rules. `values` are the client's address settings read like a saved connection's
/// keys (`url`, `brokers`, `servers`, `endpoint`, `address`); `name` is the saved connection
/// or request the command uses, else `kind`. The policy loads as for `rigel run`, `dir`
/// being where a trusted `.rigel/policy.toml` is looked for. No policy: nothing is checked.
/// `verify_tls` is false when the client skips certificate checks (`--insecure`), so
/// `forbid_insecure_tls` applies (RIGEL-AUDIT-099).
pub async fn check_direct_connect(
    opts: &PolicyOpts,
    dir: &Path,
    name: &str,
    kind: &str,
    values: &[(&str, Vec<String>)],
    verify_tls: bool,
) -> Result<()> {
    let Some(guard) = direct_guard(opts, dir)? else {
        return Ok(());
    };
    let mut t = toml::Table::new();
    for (key, list) in values {
        let list = list.iter().cloned().map(toml::Value::String).collect();
        t.insert((*key).to_owned(), toml::Value::Array(list));
    }
    let addrs = rigel_hubs::endpoints::addresses(kind, &t);
    rigel_hubs::endpoints::check_connect(Some(&guard), name, &addrs).map_err(PolicyViolation)?;
    if !verify_tls {
        rigel_hubs::endpoints::check_insecure_tls(Some(&guard), name, &addrs)
            .map_err(PolicyViolation)?;
    }
    check_addresses(&guard, name, &addrs, addrs.clone()).await
}

/// The guard of a direct command: the policy loaded as for `rigel run`, with no
/// environment and no collection, so a rule scoped by `envs` or `collections` applies only
/// when its globs match everything (`*`). `None` when no policy applies.
fn direct_guard(opts: &PolicyOpts, dir: &Path) -> Result<Option<PolicyGuard>> {
    scoped_guard(opts, dir, None, None)
}

/// [`direct_guard`] for a command that knows its environment and collection, so rules
/// scoped to them apply as in `rigel run`.
fn scoped_guard(
    opts: &PolicyOpts,
    dir: &Path,
    env: Option<&str>,
    collection: Option<&str>,
) -> Result<Option<PolicyGuard>> {
    Ok(load(opts, dir)?.map(|policy| {
        PolicyGuard::new(
            Arc::new(policy),
            env.map(str::to_owned),
            collection.map(str::to_owned),
        )
        .approving_confirmations(opts.policy_approve)
    }))
}

/// The address rules (`no_private_networks`, `deny_cidrs`) on the addresses dialed.
async fn check_addresses(
    guard: &PolicyGuard,
    name: &str,
    configured: &[(String, u16)],
    dialed: Vec<(String, u16)>,
) -> Result<()> {
    rigel_hubs::endpoints::check_dialed(
        Some(guard),
        name,
        configured,
        || Ok(dialed),
        &rigel_model::hosts::HostAliases::default(),
    )
    .await
    .map_err(PolicyViolation)?;
    Ok(())
}

/// Apply the governance policy to `rigel db` before it opens connection `name`
/// (RIGEL-AUDIT-094), as the hubs do for `rigel run`: every host the connection reaches (what
/// the file names and what the driver dials from it, an `[ssh]` bastion included) through the
/// host rules, then the address rules on what is dialed from here: through an SSH tunnel only
/// the bastion, the database being reached by it. `dir` is the collection.
pub async fn check_db_connect(
    opts: &PolicyOpts,
    dir: &Path,
    name: &str,
    spec: &rigel_db::config::ConnectionSpec,
    env: Option<&str>,
    collection: &str,
) -> Result<()> {
    let Some(guard) = scoped_guard(opts, dir, env, Some(collection))? else {
        return Ok(());
    };
    let addrs = rigel_hubs::db::connection_addresses(spec)
        .map_err(|e| anyhow::anyhow!("database connection `{name}`: {e}"))?;
    rigel_hubs::endpoints::check_connect(Some(&guard), name, &addrs).map_err(PolicyViolation)?;
    if spec.skips_tls_verification() {
        // Certificate checks off: `forbid_insecure_tls` applies (RIGEL-AUDIT-099).
        rigel_hubs::endpoints::check_insecure_tls(Some(&guard), name, &addrs)
            .map_err(PolicyViolation)?;
    }
    let dialed = match &spec.ssh {
        Some(ssh) => vec![(ssh.host.clone(), ssh.port)],
        None => addrs.clone(),
    };
    check_addresses(&guard, name, &addrs, dialed).await
}

/// Apply the governance policy to a direct client of a URL (`rigel grpc`, `rigel ws` with
/// Socket.IO and GraphQL subscriptions, `rigel sse`; RIGEL-AUDIT-094) before it connects:
/// the host rules judge the URL's `scheme://host:port/` (its own scheme, so `require_tls` and
/// scheme-pinned host patterns apply as to a `rigel run` request), then the address rules
/// the resolved host. The refusal reads as for a connection named `name`. A URL with no
/// readable host is judged as a placeholder under `.invalid`. `verify_tls` is false when the
/// client skips certificate checks (`--insecure`, `-k`), so `forbid_insecure_tls` applies
/// (RIGEL-AUDIT-098).
pub async fn check_direct_url(
    opts: &PolicyOpts,
    dir: &Path,
    name: &str,
    url: &str,
    verify_tls: bool,
) -> Result<()> {
    use rigel_engine::single::SendGuard as _;
    let Some(guard) = direct_guard(opts, dir)? else {
        return Ok(());
    };
    let scheme = url
        .split_once("://")
        .map_or("tcp", |(s, _)| s)
        .to_ascii_lowercase();
    let mut t = toml::Table::new();
    t.insert("url".into(), url.into());
    let mut addrs = rigel_hubs::endpoints::addresses(&scheme, &t);
    if addrs.is_empty() {
        // `addresses` skips values it cannot judge (`{{variables}}`); fail closed.
        addrs.push(("unreadable-url.invalid".into(), 1));
    }
    for (h, p) in &addrs {
        let target = format!("{scheme}://{}:{p}/", bracket(h));
        let op = if verify_tls {
            "connect"
        } else {
            "connect-insecure"
        };
        guard.check_op(op, &target).map_err(|e| {
            PolicyViolation(format!(
                "connection `{name}` to {h}:{p} refused by policy: {e}"
            ))
        })?;
    }
    check_addresses(&guard, name, &addrs, addrs.clone()).await
}

/// `host`, in brackets when it is an IPv6 address.
fn bracket(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

#[derive(Serialize)]
struct CheckOut {
    file: String,
    rules: Vec<String>,
    /// `[[read_requests]]` entry ids (ADR 0047).
    read_requests: Vec<String>,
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
    /// Requests a `read_only` rule counts as reads despite their method, with the reason.
    reads: Vec<ReadRow>,
    obligations: Vec<String>,
}

#[derive(Serialize)]
struct ReadRow {
    request: String,
    reason: String,
}

/// Dispatch `rigel policy ...`; `Ok(false)` means something would be blocked.
pub fn run(args: PolicyArgs, json: bool) -> Result<bool> {
    match args.command {
        PolicyCommand::Check { file } => {
            let p = rigel_policy::load_file(&file, Level::Org)?;
            let ids: Vec<String> = p.rules().iter().map(|r| r.id.clone()).collect();
            let reads: Vec<String> = p.read_requests().iter().map(|r| r.id.clone()).collect();
            if json {
                json_out::emit(
                    "policy",
                    true,
                    &CheckOut {
                        file: file.display().to_string(),
                        rules: ids,
                        read_requests: reads,
                    },
                    &[],
                );
            } else if reads.is_empty() {
                println!("{}: ok ({} rule(s))", file.display(), ids.len());
            } else {
                println!(
                    "{}: ok ({} rule(s), {} read request(s))",
                    file.display(),
                    ids.len(),
                    reads.len()
                );
                for r in p.read_requests() {
                    println!("  read request {}: {}", r.id, r.describe());
                }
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
            let reads = policy.run_reads(&ctx);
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
                        reads: reads
                            .iter()
                            .map(|(request, reason)| ReadRow {
                                request: request.clone(),
                                reason: reason.clone(),
                            })
                            .collect(),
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
                for (r, why) in &reads {
                    println!("  READ {r}: allowed as a read ({why})");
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
