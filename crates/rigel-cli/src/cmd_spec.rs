//! `rigel lint` and `rigel docs`: OpenAPI/Swagger linting and documentation sites.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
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

/// Load `path` as a contract checker for `--contract`.
pub fn load_contract(
    path: &Path,
) -> Result<std::sync::Arc<dyn rigel_engine::contract::ContractChecker>> {
    Ok(std::sync::Arc::new(
        rigel_spec::contract::SpecContract::load(path)?,
    ))
}

/// Arguments of `rigel spec`.
#[derive(Args)]
pub struct SpecArgs {
    #[command(subcommand)]
    cmd: SpecCmd,
}

#[derive(Subcommand)]
enum SpecCmd {
    /// Compare two specs and report breaking changes (exit 1 when there are any).
    Diff(DiffArgs),
    /// Generate editable test requests from a spec.
    GenTests(GenTestsArgs),
}

/// Output format of `rigel spec diff`.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum DiffFormat {
    /// One line per change.
    Human,
    /// One JSON document (same as the global `--json`).
    Json,
    /// A Markdown report.
    Markdown,
}

#[derive(Args)]
struct DiffArgs {
    /// The baseline spec (what clients were built against).
    old: PathBuf,
    /// The new spec.
    new: PathBuf,
    /// Output format.
    #[arg(short, long, value_enum, default_value = "human")]
    format: DiffFormat,
    /// Write the report to a file instead of stdout.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Exit 0 even when there are breaking changes.
    #[arg(long)]
    no_fail: bool,
}

#[derive(Args)]
struct GenTestsArgs {
    /// OpenAPI 3.0/3.1 or Swagger 2.0 file.
    spec: PathBuf,
    /// Target folder (a collection directory is created when it is not one).
    #[arg(short, long, default_value = "generated-tests")]
    out: PathBuf,
    /// Kinds to generate, comma-separated: positive, missing-required,
    /// invalid-type, boundary, enum, auth-missing (default: all).
    #[arg(long, value_delimiter = ',')]
    kinds: Vec<String>,
    /// Only operations with this tag (repeatable).
    #[arg(long)]
    tag: Vec<String>,
    /// Collection variable that holds the server URL.
    #[arg(long, default_value = "base_url")]
    base_url_var: String,
    /// List what would be written without touching the disk.
    #[arg(long)]
    dry_run: bool,
}

/// Run `rigel spec ...`; `Ok(false)` means breaking changes were found.
pub fn spec(args: SpecArgs, json: bool) -> Result<bool> {
    match args.cmd {
        SpecCmd::Diff(a) => spec_diff(a, json),
        SpecCmd::GenTests(a) => gen_tests(a, json).map(|()| true),
    }
}

fn spec_diff(a: DiffArgs, json: bool) -> Result<bool> {
    let old = rigel_spec::Spec::load(&a.old)?;
    let new = rigel_spec::Spec::load(&a.new)?;
    let report = rigel_spec::diff::diff(&old, &new);
    let ok = a.no_fail || !report.has_breaking();
    if json || a.format == DiffFormat::Json {
        let data = report.to_json();
        if json {
            json_out::emit("spec-diff", ok, &data, &[]);
        } else {
            let text = serde_json::to_string_pretty(&data)?;
            write_or_print(a.output.as_deref(), &text)?;
        }
    } else {
        let text = match a.format {
            DiffFormat::Markdown => report.render_markdown(),
            _ => report.render_human(),
        };
        write_or_print(a.output.as_deref(), text.trim_end())?;
    }
    Ok(ok)
}

fn write_or_print(out: Option<&Path>, text: &str) -> Result<()> {
    match out {
        Some(p) => std::fs::write(p, format!("{text}\n")).map_err(|e| io_err(p, e))?,
        None => println!("{text}"),
    }
    Ok(())
}

#[derive(Serialize)]
struct GenData {
    out: String,
    tests: usize,
    files: Vec<String>,
}

fn gen_tests(a: GenTestsArgs, json: bool) -> Result<()> {
    use rigel_spec::testgen::{CaseKind, GenOptions};
    let spec = rigel_spec::Spec::load(&a.spec)?;
    let mut opts = GenOptions {
        base_url_var: a.base_url_var.clone(),
        tags: a.tag.clone(),
        ..GenOptions::default()
    };
    if !a.kinds.is_empty() {
        opts.kinds = a
            .kinds
            .iter()
            .map(|k| {
                CaseKind::parse(k.trim()).ok_or_else(|| anyhow::anyhow!("unknown test kind {k:?}"))
            })
            .collect::<Result<_>>()?;
    }
    let tests = rigel_spec::testgen::generate(&spec, &opts);
    let files: Vec<String> = if a.dry_run {
        tests.iter().map(|t| t.rel_path()).collect()
    } else {
        rigel_spec::testgen::write(&spec, &tests, &opts, &a.out)?
            .iter()
            .map(|p| {
                p.strip_prefix(&a.out)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    };
    if json {
        json_out::emit(
            "spec-gen-tests",
            true,
            &GenData {
                out: a.out.display().to_string(),
                tests: tests.len(),
                files,
            },
            &[],
        );
    } else {
        for f in &files {
            println!("{f}");
        }
        println!(
            "{} {} test request(s) {} {}",
            if a.dry_run { "would write" } else { "wrote" },
            tests.len(),
            if a.dry_run { "to" } else { "to" },
            a.out.display()
        );
    }
    Ok(())
}
