//! `rigel scan secrets <dir>`: find credentials committed in collections, environments and
//! history. Findings are redacted (file, line, rule, short prefix); the secret is never
//! printed. Exit code 1 when anything at or above `--fail-on` is found.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use rigel_secretscan::{Finding, Severity};
use serde::Serialize;

use crate::json_out;

/// `rigel scan ...`.
#[derive(Args)]
pub struct ScanArgs {
    #[command(subcommand)]
    command: ScanCommand,
}

/// Lowest severity that fails the command.
#[derive(Clone, Copy, ValueEnum)]
enum FailOn {
    Low,
    Medium,
    High,
}

#[derive(Subcommand)]
enum ScanCommand {
    /// Scan a directory tree for committed secrets (AWS, GitHub, Slack, Stripe, private
    /// keys, signed JWTs, high-entropy Authorization values).
    Secrets {
        /// Directory to scan.
        dir: PathBuf,
        /// Fail (exit 1) at this severity or above.
        #[arg(long, value_enum, default_value = "low")]
        fail_on: FailOn,
    },
}

#[derive(Serialize)]
struct Out {
    scanned: String,
    findings: Vec<Finding>,
}

fn level(f: FailOn) -> Severity {
    match f {
        FailOn::Low => Severity::Low,
        FailOn::Medium => Severity::Medium,
        FailOn::High => Severity::High,
    }
}

/// Run `rigel scan`.
pub fn run(args: ScanArgs, json: bool) -> Result<bool> {
    let ScanCommand::Secrets { dir, fail_on } = args.command;
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let findings =
        rigel_secretscan::scan_dir(&dir).with_context(|| format!("scanning {}", dir.display()))?;
    let ok = !findings.iter().any(|f| f.severity >= level(fail_on));
    if json {
        json_out::emit(
            "scan",
            ok,
            &Out {
                scanned: dir.display().to_string(),
                findings,
            },
            &[],
        );
    } else {
        for f in &findings {
            println!(
                "{}:{}:{}: {} [{:?}] {}",
                f.file, f.line, f.column, f.rule, f.severity, f.redacted
            );
        }
        println!("{} finding(s) in {}", findings.len(), dir.display());
    }
    Ok(ok)
}
