//! `rigel lint` and `rigel docs`: OpenAPI/Swagger linting and documentation sites.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Args, ValueEnum};
use rigel_spec::SpecError;
use rigel_spec::diag::{Diagnostic, Severity, Summary};
use rigel_spec::docs::{self, DocsOptions};
use rigel_spec::lint::{self, LintConfig, RULES};
use serde::Serialize;

use crate::json_out;

/// Output format of `rigel lint`.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LintFormat {
    /// `file:line:col  severity  rule  message` lines.
    Human,
    /// One JSON document (same as the global `--json`).
    Json,
    /// SARIF 2.1.0 for GitHub code scanning.
    Sarif,
}

/// Severity at which `rigel lint` exits with 1.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FailOn {
    /// Only errors fail the run (default).
    Error,
    /// Warnings and errors fail.
    Warning,
    /// Infos, warnings and errors fail.
    Info,
    /// Any finding fails.
    Hint,
    /// Never exit 1 because of findings.
    Never,
}

/// Arguments of `rigel lint`.
#[derive(Args)]
pub struct LintArgs {
    /// OpenAPI 3.0/3.1 or Swagger 2.0 file (JSON or YAML).
    #[arg(required_unless_present = "list_rules")]
    pub spec: Option<PathBuf>,
    /// Rule configuration (default: `.rigel-lint.toml` next to the spec or in a parent directory).
    #[arg(short, long)]
    pub config: Option<PathBuf>,
    /// Output format.
    #[arg(short, long, value_enum, default_value = "human")]
    pub format: LintFormat,
    /// Lowest severity that makes the command exit with 1.
    #[arg(long, value_enum, default_value = "error")]
    pub fail_on: FailOn,
    /// Print the available rules and exit.
    #[arg(long)]
    pub list_rules: bool,
}

#[derive(Serialize)]
struct LintData<'a> {
    file: &'a str,
    summary: Summary,
    diagnostics: &'a [Diagnostic],
}

fn io_err(path: &Path, e: std::io::Error) -> anyhow::Error {
    SpecError::Io {
        path: path.display().to_string(),
        source: e,
    }
    .into()
}

/// Run `rigel lint`; `Ok(false)` means findings reached the `--fail-on` level.
pub fn lint(args: LintArgs, json: bool) -> Result<bool> {
    if args.list_rules {
        for r in RULES {
            println!(
                "{:<28} {:<8} {}{}",
                r.id,
                r.severity.as_str(),
                if r.enabled { "" } else { "(off by default) " },
                r.summary
            );
        }
        return Ok(true);
    }
    let Some(spec_path) = args.spec else {
        anyhow::bail!("a spec file is required");
    };
    let text = std::fs::read_to_string(&spec_path).map_err(|e| io_err(&spec_path, e))?;
    let dir = spec_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let cfg_path = match &args.config {
        Some(p) => Some(p.clone()),
        None => std::fs::canonicalize(dir)
            .ok()
            .and_then(|d| lint::discover_config(&d)),
    };
    let cfg = match cfg_path {
        Some(p) => LintConfig::load(&p)?,
        None => LintConfig::default(),
    };
    let diags = lint::lint_text(&text, Some(dir), &cfg);
    let shown = spec_path.to_string_lossy().replace('\\', "/");
    let threshold = match args.fail_on {
        FailOn::Error => Some(Severity::Error),
        FailOn::Warning => Some(Severity::Warning),
        FailOn::Info => Some(Severity::Info),
        FailOn::Hint => Some(Severity::Hint),
        FailOn::Never => None,
    };
    let ok = threshold.is_none_or(|t| diags.iter().all(|d| d.severity > t));

    if args.format == LintFormat::Sarif {
        println!("{}", lint::render_sarif(&shown, &diags));
    } else if json || args.format == LintFormat::Json {
        json_out::emit(
            "lint",
            ok,
            &LintData {
                file: &shown,
                summary: Summary::of(&diags),
                diagnostics: &diags,
            },
            &[],
        );
    } else {
        print!("{}", lint::render_human(&shown, &diags));
    }
    Ok(ok)
}

/// Arguments of `rigel docs`.
#[derive(Args)]
pub struct DocsArgs {
    /// OpenAPI/Swagger file, or a Rigel collection directory.
    pub input: PathBuf,
    /// Output directory for the static site.
    #[arg(short, long, default_value = "site")]
    pub out: PathBuf,
    /// Page title (default: the spec's `info.title`).
    #[arg(long)]
    pub title: Option<String>,
}

#[derive(Serialize)]
struct DocsData {
    out: String,
    files: Vec<String>,
}

/// Run `rigel docs`.
pub fn docs(args: DocsArgs, json: bool) -> Result<()> {
    let spec = docs::load_input(&args.input)?;
    let files = docs::render(
        &spec,
        &DocsOptions {
            title: args.title.clone(),
        },
    );
    docs::write_site(&files, &args.out)?;
    let names: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    if json {
        json_out::emit(
            "docs",
            true,
            &DocsData {
                out: args.out.display().to_string(),
                files: names,
            },
            &[],
        );
    } else {
        println!(
            "Wrote documentation to {} ({})",
            args.out.display(),
            names.join(", ")
        );
    }
    Ok(())
}
