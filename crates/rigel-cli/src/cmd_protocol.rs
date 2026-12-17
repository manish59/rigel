//! `rigel protocol run | sign-step | report | verify | freeze | status`: validation protocol runs and their evidence
//! folder (ADR 0041, `docs/validation.md`).
//!
//! Exit codes of `run`: 0 every step passed, 1 any deviation or an incomplete scope (a
//! requirement no step of the run tested, or a `--folder` run), 2 setup error (also for the
//! other subcommands); pending manual steps alone exit 0. `verify` exits 1 when a file differs.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::{Args, Subcommand};
use rigel_assure::protocol::{
    Evidence, ManualResult, PolicyHook, ProtocolOptions, ReportOptions, SignOptions, StepResult,
    add_report, fingerprint, run_protocol, sign_step, verify,
};
use rigel_assure::protocol_policy::GovernanceHook;
use rigel_assure::protocols::Protocols;

use crate::{cmd_policy, cmd_trust, json_out};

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
        /// Refuse to run unless this commit carries a freeze tag (`rigel protocol freeze`).
        #[arg(long)]
        require_frozen: bool,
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
    /// Render a PDF report of an evidence folder and add it to the folder (kept in its history
    /// like a signature; results never change).
    Report {
        /// Evidence folder written by `rigel protocol run`.
        evidence_dir: PathBuf,
        /// A Typst template (the project's reports/*.typ); default: the built-in report.
        #[arg(long)]
        template: Option<PathBuf>,
        /// Write a PDF (the default and only format; accepted for scripts that say so).
        #[arg(long)]
        pdf: bool,
        /// Write PDF/A-2b (archival).
        #[arg(long)]
        pdfa: bool,
    },
    /// Check every file of an evidence folder against its SHA256SUMS.
    Verify {
        /// Evidence folder.
        evidence_dir: PathBuf,
    },
    /// Freeze the approved protocol: create an annotated git tag on HEAD. Refused unless the
    /// tree is clean, the tag is new, the project validates and every requirement has a test.
    /// Nothing is pushed.
    Freeze {
        /// Project root.
        project: PathBuf,
        /// Name of the tag, e.g. protocol-v1.
        #[arg(long)]
        tag: String,
        /// A message for the tag (who approved it, why).
        #[arg(long)]
        message: Option<String>,
        /// Run git in the folder even if it is not trusted (git reads the repository's
        /// configuration).
        #[arg(long)]
        trust: bool,
    },
    /// Show the latest freeze tag, whether HEAD is it, and the files changed since.
    Status {
        /// Project root.
        project: PathBuf,
        /// Run git in the folder even if it is not trusted.
        #[arg(long)]
        trust: bool,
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
            require_frozen,
            policy,
        } => {
            run_cmd(
                project,
                environment,
                tester,
                out,
                folder,
                trust,
                require_frozen,
                policy,
                json,
            )
            .await
        }
        ProtocolCommand::Freeze {
            project,
            tag,
            message,
            trust,
        } => freeze_cmd(project, tag, message, trust, json).await,
        ProtocolCommand::Status { project, trust } => status_cmd(project, trust, json).await,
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
        ProtocolCommand::Report {
            evidence_dir,
            template,
            pdf: _,
            pdfa,
        } => report_cmd(evidence_dir, template, pdfa, json).await,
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
    require_frozen: bool,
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
            Arc::new(GovernanceHook::new(
                Arc::new(p),
                policy_opts.policy_approve,
                "(re-run with --policy-approve to confirm)",
            ))
        });
    let mut o = ProtocolOptions::new(project, tester);
    o.environment = Some(environment);
    o.out = out;
    o.folder = folder;
    o.require_frozen = require_frozen;
    o.trust = decided;
    o.protocols = Some(Arc::new(Protocols));
    o.policy = policy.clone().map(|p| p as Arc<dyn PolicyHook>);
    let run = run_protocol(o).await?;
    // Untested requirements or a `--folder` run never exit 0 (RIGEL-AUDIT-026).
    let mut ok =
        run.evidence.ok() && run.evidence.untested().is_empty() && run.evidence.scope.is_none();
    let mut refused = Vec::new();
    if let Some(p) = &policy {
        refused.extend(p.denials());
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
                "frozen_tag": ev.frozen_tag,
                "changed_since_freeze": ev.changed_since_freeze,
                "frozen_digest_mismatch": ev.frozen_digest_mismatch,
                "pending": ev.pending(),
                "verdict": ev.verdict(),
                "scope": ev.scope,
                "untested": ev.untested(),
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
    println!("{}", ev.freeze_line().1);
    if let Some(f) = &ev.scope {
        println!("PARTIAL RUN: only items below `{f}` are steps");
    }
    // IQ, OQ, PQ, then steps without a phase; the sort is stable so run order holds inside a phase.
    let mut steps: Vec<_> = ev.steps.iter().collect();
    steps.sort_by_key(|s| s.phase.map_or(u8::MAX, |p| p as u8));
    for s in steps {
        let mark = match s.result {
            StepResult::Pass => "pass   ",
            StepResult::Fail => "FAIL   ",
            StepResult::Skipped => "skipped",
            StepResult::Pending => "pending",
        };
        let phase = s.phase.map_or("  ", |p| p.as_str());
        println!("{mark} {phase} {}: {}", s.path, s.actual);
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
    let untested = ev.untested();
    if !untested.is_empty() {
        println!(
            "INCOMPLETE: requirement(s) not tested by this run: {}",
            untested.join(", ")
        );
    }
    println!("verdict: {}", ev.verdict_text());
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

async fn report_cmd(
    dir: PathBuf,
    template: Option<PathBuf>,
    pdfa: bool,
    json: bool,
) -> Result<bool, String> {
    let d = dir.clone();
    let out = tokio::task::spawn_blocking(move || add_report(&d, ReportOptions { template, pdfa }))
        .await
        .map_err(|e| e.to_string())??;
    if json {
        json_out::emit("protocol", true, &out, &[]);
    } else {
        for w in &out.warnings {
            eprintln!("warning: {w}");
        }
        println!(
            "wrote {} ({}template {}) in {}",
            out.output,
            if out.pdfa { "PDF/A-2b, " } else { "" },
            out.template,
            dir.display()
        );
        println!("sha256: {}", out.sha256);
        println!(
            "fingerprint: {} (sha256 of SHA256SUMS; record it outside the folder)",
            out.fingerprint
        );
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

/// Git reads the repository's configuration (and settings can run programs), so freezing and
/// the status only run in a folder the user trusts.
fn require_trust(project: &std::path::Path, trust: bool, what: &str) -> Result<(), String> {
    if cmd_trust::decide(project, trust) == rigel_engine::Trust::Full {
        Ok(())
    } else {
        Err(format!(
            "{what} runs git in {}, which is not trusted: run `rigel trust {}` or pass --trust",
            project.display(),
            project.display()
        ))
    }
}

async fn freeze_cmd(
    project: PathBuf,
    tag: String,
    message: Option<String>,
    trust: bool,
    json: bool,
) -> Result<bool, String> {
    require_trust(&project, trust, "freezing")?;
    let root = project.clone();
    let res = tokio::task::spawn_blocking(move || {
        rigel_assure::freeze::freeze(&root, &tag, message.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?;
    let out = res.map_err(|r| {
        format!(
            "not frozen:\n{}",
            r.reasons
                .iter()
                .map(|x| format!("  - {x}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    })?;
    if json {
        json_out::emit("protocol", true, &out, &[]);
    } else {
        println!(
            "frozen: tag {} on {} ({} requirement(s), {} test(s))",
            out.tag,
            out.commit.chars().take(12).collect::<String>(),
            out.requirements,
            out.tests
        );
        println!("protocol digest: sha256:{}", out.sha256);
        println!(
            "nothing was pushed. To publish the freeze:\n  {}",
            out.push_command
        );
        println!(
            "On GitHub, add a tag protection rule (or a ruleset) for this tag name and publish a \
             release from it: that makes the freeze tamper-resistant."
        );
    }
    Ok(true)
}

async fn status_cmd(project: PathBuf, trust: bool, json: bool) -> Result<bool, String> {
    require_trust(&project, trust, "the freeze status")?;
    let s = tokio::task::spawn_blocking(move || rigel_assure::freeze::status(&project))
        .await
        .map_err(|e| e.to_string())?;
    if json {
        json_out::emit("protocol", true, &s, &[]);
        return Ok(true);
    }
    println!("{}", s.headline());
    if let Some(e) = &s.error {
        eprintln!("warning: {e}");
    }
    if let Some(l) = &s.latest {
        println!("latest freeze tag: {} ({})", l.name, l.commit);
        if let Some(h) = &s.head {
            println!(
                "HEAD {}: {}",
                h.chars().take(12).collect::<String>(),
                if s.is_frozen() {
                    "is frozen"
                } else if s.frozen_tag.is_some() {
                    "has the freeze tag but the protocol changed"
                } else {
                    "is not the frozen commit"
                }
            );
        }
        for f in &s.changed {
            println!("changed since freeze: {f}");
        }
    }
    Ok(true)
}
