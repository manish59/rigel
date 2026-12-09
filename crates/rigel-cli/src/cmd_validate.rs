//! `rigel validate [PATH]`: check a project, a collection or one file and print every problem
//! as `file:line: level[code]: message` with a fix hint. Exit code 1 when there is an error
//! (warnings alone pass); `--json` prints the report in the standard envelope. Problems never
//! quote values, so the output is safe to paste into an issue or hand to an AI agent.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use rigel_workspace::validate::{self, Level};

use crate::json_out;

/// Arguments of `rigel validate`.
#[derive(Args)]
pub struct ValidateArgs {
    /// Project root, collection folder or file (default: the current folder).
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Treat warnings as errors (exit 1 when there is any problem).
    #[arg(long)]
    strict: bool,
}

/// Run `rigel validate`.
pub fn run(args: ValidateArgs, json: bool) -> Result<bool> {
    let report = validate::validate(&args.path);
    let ok = report.ok() && !(args.strict && report.warnings > 0);
    if json {
        json_out::emit("validate", ok, &report, &[]);
        return Ok(ok);
    }
    for p in &report.problems {
        println!("{p}");
    }
    let errors = report.errors;
    let warnings = report.warnings;
    let files = report.files;
    if report.problems.is_empty() {
        println!("ok: {files} file(s) checked, no problems");
    } else {
        let worst = report
            .problems
            .iter()
            .map(|p| p.level)
            .max()
            .unwrap_or(Level::Warning);
        println!(
            "{}: {files} file(s) checked, {errors} error(s), {warnings} warning(s)",
            if worst == Level::Error {
                "failed"
            } else {
                "ok"
            }
        );
    }
    Ok(ok)
}
