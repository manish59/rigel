//! `rigel protocol run | sign-step | verify`: validation protocol runs and their evidence
//! folder (ADR 0041, `docs/validation.md`).
//!
//! Exit codes of `run`: 0 every step passed, 1 any deviation, 2 setup error (also for the
//! other subcommands). `verify` exits 1 when a file differs.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use clap::{Args, Subcommand};
use rigel_assure::protocol::{
    Evidence, ManualResult, PolicyHook, ProtocolOptions, SignOptions, StepResult, fingerprint,
    run_protocol, sign_step, verify,
};
use rigel_model::{Collection, Environment};
use rigel_policy::{Location, Policy, PolicyGuard, RunContext};

use crate::{cmd_policy, cmd_trust, e2e_protocols, json_out};

/// `rigel protocol ...`.
#[derive(Args)]
pub struct ProtocolArgs {
    #[command(subcommand)]
    command: ProtocolCommand,
}

#[derive(Subcommand)]
enum ProtocolCommand {
    /// Run every test that verifies a requirement (and list the manual steps), then write the
    /// evidence folder: evidence.json, report.html, captures and SHA256SUMS.
    Run {
        /// Project root.
        project: PathBuf,
        /// Environment to run in. A production environment stays read-only.
        #[arg(short = 'e', long = "env")]
        environment: String,
        /// Name of the person running the protocol.
        #[arg(long)]
        tester: String,
        /// Evidence folder (default: <project>/.rigel/evidence/<UTC time>-<commit>); it must
        /// not exist yet.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Only items below this folder (relative to the project root).
        #[arg(long)]
        folder: Option<String>,
        /// Run scripts and db/message steps even if the folder is not trusted.
        #[arg(long)]
        trust: bool,
        #[command(flatten)]
        policy: cmd_policy::PolicyOpts,
    },
    /// Record the result of a manual step in an evidence folder.
    SignStep {
        /// Evidence folder written by `rigel protocol run`.
        evidence_dir: PathBuf,
        /// Path of the manual step, as shown in the report.
        step: String,
        /// Verdict: pass or fail.
        #[arg(long)]
        result: String,
        /// Name of the person who did the step.
        #[arg(long)]
        tester: String,
        /// A comment for the record.
        #[arg(long)]
        comment: Option<String>,
        /// A screenshot to keep with the evidence.
        #[arg(long)]
        screenshot: Option<PathBuf>,
    },
    /// Check every file of an evidence folder against its SHA256SUMS.
    Verify {
        /// Evidence folder.
        evidence_dir: PathBuf,
    },
}

/// Dispatch `rigel protocol ...`.
pub async fn run(args: ProtocolArgs, json: bool) -> Result<bool> {
    let res = match args.command {
        ProtocolCommand::Run {
            project,
            environment,
            tester,
            out,
            folder,
            trust,
            policy,
        } => {
            run_cmd(
                project,
                environment,
                tester,
                out,
                folder,
                trust,
                policy,
                json,
            )
            .await
        }
        ProtocolCommand::SignStep {
            evidence_dir,
            step,
            result,
            tester,
            comment,
            screenshot,
        } => {
            sign_cmd(
                evidence_dir,
                step,
                result,
                tester,
                comment,
                screenshot,
                json,
            )
            .await
        }
        ProtocolCommand::Verify { evidence_dir } => verify_cmd(evidence_dir, json).await,
    };
    match res {
        Ok(ok) => Ok(ok),
        Err(e) => {
            // Setup errors exit 2, not the generic classes of the other commands.
            if json {
                let _ = json_out::emit_error("protocol", &anyhow::anyhow!(e));
            } else {
                eprintln!("error: {e}");
            }
            std::process::exit(2);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_cmd(
    project: PathBuf,
    environment: String,
    tester: String,
    out: Option<PathBuf>,
    folder: Option<String>,
    trust: bool,
    policy_opts: cmd_policy::PolicyOpts,
    json: bool,
) -> Result<bool, String> {
    if tester.trim().is_empty() {
        return Err("--tester must not be empty".into());
    }
    let decided = cmd_trust::decide(&project, trust);
    if decided != rigel_engine::Trust::Full {
        return Err(format!(
            "a protocol run executes the test scripts, and {} is not trusted: run \
             `rigel trust {}` or pass --trust",
            project.display(),
            project.display()
        ));
    }
    let policy = cmd_policy::load(&policy_opts, &project)
        .map_err(|e| format!("{e:#}"))?
        .map(|p| {
            Arc::new(CliPolicy {
                policy: Arc::new(p),
                approve: policy_opts.policy_approve,
                guards: Mutex::new(Vec::new()),
            })
        });
    let mut o = ProtocolOptions::new(project, tester);
    o.environment = Some(environment);
    o.out = out;
    o.folder = folder;
    o.trust = decided;
    o.protocols = Some(Arc::new(e2e_protocols::Protocols));
    o.policy = policy.clone().map(|p| p as Arc<dyn PolicyHook>);
    let run = run_protocol(o).await?;
    let mut ok = run.evidence.ok();
    let mut refused = Vec::new();
    if let Some(p) = &policy {
        for g in p.guards.lock().map(|g| g.clone()).unwrap_or_default() {
            refused.extend(g.denials());
        }
    }
    if !refused.is_empty() {
        ok = false;
    }
    let ev = &run.evidence;
    if json {
        json_out::emit(
            "protocol",
            ok,
            &serde_json::json!({
                "evidence": run.dir.display().to_string(),
                "dry_run": ev.dry_run,
                "dry_run_reason": ev.dry_run_reason,
                "pending": ev.pending(),
                "fingerprint": run.fingerprint,
                "policy_refused": refused.len(),
                "steps": ev.steps.len(),
                "deviations": ev.deviations,
                "traceability": ev.traceability,
            }),
            &[],
        );
    } else {
        print_summary(ev);
        for d in &refused {
            eprintln!(
                "policy: refused {} {}: {}",
                d.method,
                d.url,
                d.reason.as_deref().unwrap_or(&d.decision)
            );
        }
        println!("evidence: {}", run.dir.display());
        println!(
            "fingerprint: {} (sha256 of SHA256SUMS; record it outside the folder)",
            run.fingerprint
        );
    }
    Ok(ok)
}

fn print_summary(ev: &Evidence) {
    if ev.dry_run {
        println!(
            "DRY RUN: NOT EVIDENCE ({})",
            ev.dry_run_reason
                .as_deref()
                .unwrap_or("uncommitted changes")
        );
    }
    for s in &ev.steps {
        let mark = match s.result {
            StepResult::Pass => "pass   ",
            StepResult::Fail => "FAIL   ",
            StepResult::Skipped => "skipped",
            StepResult::Pending => "pending",
        };
        println!("{mark} {}: {}", s.path, s.actual);
    }
    for d in ev.deviations.iter().filter(|d| d.kind == "setup-failed") {
        println!("SETUP FAILED {}: {}", d.step, d.detail);
    }
    println!(
        "{} step(s), {} deviation(s)",
        ev.steps.len(),
        ev.deviations.len()
    );
    if ev.pending() > 0 {
        println!("INCOMPLETE: {} manual step(s) pending", ev.pending());
    }
}

/// The governance policy of a protocol run, with the guards it handed out.
struct CliPolicy {
    policy: Arc<Policy>,
    approve: bool,
    guards: Mutex<Vec<Arc<PolicyGuard>>>,
}

impl PolicyHook for CliPolicy {
    fn preflight(&self, c: &Collection, env: Option<&Environment>) -> Result<(), String> {
        let ctx = RunContext {
            environment: env.map(|e| e.name.as_str()),
            collection: Some(&c.meta.name),
            location: Location::Local,
            requests: cmd_policy::run_facts(c, env, &BTreeMap::new()),
        };
        cmd_policy::preflight(&self.policy, &ctx, self.approve).map_err(|e| format!("{e:#}"))
    }

    fn guard(
        &self,
        c: &Collection,
        env: Option<&Environment>,
    ) -> Arc<dyn rigel_engine::single::SendGuard> {
        let g = cmd_policy::guard(
            &self.policy,
            env.map(|e| e.name.as_str()),
            &c.meta.name,
            self.approve,
        );
        if let Ok(mut all) = self.guards.lock() {
            all.push(g.clone());
        }
        g
    }
}

async fn sign_cmd(
    dir: PathBuf,
    step: String,
    result: String,
    tester: String,
    comment: Option<String>,
    screenshot: Option<PathBuf>,
    json: bool,
) -> Result<bool, String> {
    let result = ManualResult::parse(&result)
        .ok_or_else(|| format!("--result must be `pass` or `fail`, not `{result}`"))?;
    let opts = SignOptions {
        step: step.clone(),
        result,
        tester,
        comment,
        screenshot,
    };
    let d = dir.clone();
    let ev = tokio::task::spawn_blocking(move || sign_step(&d, opts))
        .await
        .map_err(|e| e.to_string())??;
    if json {
        json_out::emit(
            "protocol",
            true,
            &serde_json::json!({ "evidence": dir.display().to_string(), "step": step,
                "deviations": ev.deviations, "traceability": ev.traceability }),
            &[],
        );
    } else {
        println!("recorded {step} in {}", dir.display());
        if let Ok(f) = fingerprint(&dir) {
            println!("fingerprint: {f} (sha256 of SHA256SUMS; record it outside the folder)");
        }
    }
    Ok(true)
}

async fn verify_cmd(dir: PathBuf, json: bool) -> Result<bool, String> {
    let report = tokio::task::spawn_blocking(move || verify(&dir))
        .await
        .map_err(|e| e.to_string())??;
    if json {
        json_out::emit("protocol", report.ok(), &report, &[]);
    } else {
        print!("{}", report.to_text());
    }
    Ok(report.ok())
}
