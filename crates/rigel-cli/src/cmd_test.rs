//! `rigel test <path>`: run code-first test files (`*.test.js`) with the same
//! engine, sandbox and reporters as `rigel run`.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Args;
use rigel_engine::{HttpClient, RunOptions, Runner, Shard, TestFile};
use rigel_model::fs::load_collection;
use rigel_script::{Engines, Limits, VarMap};

use crate::cmd_check::{fill_secrets, pick_env, secret_env_name};
use crate::cmd_send::find_collection_root;
use crate::{Reporter, json_out, report, report_html, report_md};

/// Arguments of `rigel test <path>` (without a subcommand).
#[derive(Args)]
pub struct FilesArgs {
    /// Test files or directories searched for `*.test.js` (default: `tests/`,
    /// else the current directory).
    paths: Vec<PathBuf>,
    /// Collection directory for `rigel.send` (default: the nearest `rigel.toml`
    /// above the first path; without one only `rigel.request` works).
    #[arg(long, value_name = "DIR")]
    collection: Option<PathBuf>,
    /// Environment name (from `environments/`) or path to an environment file.
    #[arg(short, long)]
    environment: Option<String>,
    /// Set an environment variable: KEY=VALUE (repeatable).
    #[arg(long = "env-var", value_name = "KEY=VALUE")]
    env_vars: Vec<String>,
    /// Run only tests whose full name (`suite > test`) matches this regex.
    #[arg(long, value_name = "REGEX")]
    grep: Option<String>,
    /// Reporters to use (repeatable).
    #[arg(short, long, value_enum, default_values_t = [Reporter::Cli])]
    reporters: Vec<Reporter>,
    /// Where to write the JSON report.
    #[arg(long, value_name = "PATH", default_value = "rigel-test-report.json")]
    report_json: PathBuf,
    /// Where to write the JUnit XML report.
    #[arg(long, value_name = "PATH", default_value = "rigel-test-report.xml")]
    report_junit: PathBuf,
    /// Where to write the markdown report.
    #[arg(long, value_name = "PATH", default_value = "rigel-test-report.md")]
    report_markdown: PathBuf,
    /// Where to write the HTML report.
    #[arg(long, value_name = "PATH", default_value = "rigel-test-report.html")]
    report_html: PathBuf,
    /// Per-file time limit, in milliseconds (a file's tests run inside one script).
    #[arg(long = "timeout-script", value_name = "MS", default_value_t = 60_000)]
    timeout_script: u64,
    /// Default request timeout, in milliseconds.
    #[arg(long = "timeout-request", value_name = "MS")]
    timeout_request: Option<u64>,
    /// Run up to N test files at once.
    #[arg(long, value_name = "N")]
    parallel: Option<usize>,
    /// Run only shard I of N (1-based) of the files, by a stable hash of the path.
    #[arg(long, value_name = "I/N")]
    shard: Option<String>,
    /// Show console output from tests.
    #[arg(short, long)]
    verbose: bool,
}

/// Collect test files below `path` (a file is taken as is), sorted.
fn collect(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
        .with_context(|| format!("reading {}", path.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('.') || name == "node_modules" || name == "target" {
            continue;
        }
        if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            collect(&p, out)?;
        } else if rigel_script::codefirst::is_test_file(&name) {
            out.push(p);
        }
    }
    Ok(())
}

/// Run `rigel test <path>`; false when a test failed.
pub async fn run(args: FilesArgs, json: bool) -> Result<bool> {
    let shard = args
        .shard
        .as_deref()
        .map(Shard::parse)
        .transpose()
        .map_err(|e| anyhow::anyhow!(e))?;
    if args.parallel == Some(0) {
        bail!("--parallel must be at least 1");
    }
    let roots = if args.paths.is_empty() {
        vec![if Path::new("tests").is_dir() {
            PathBuf::from("tests")
        } else {
            PathBuf::from(".")
        }]
    } else {
        args.paths.clone()
    };
    let mut paths = Vec::new();
    for r in &roots {
        if !r.exists() {
            bail!("{} does not exist", r.display());
        }
        collect(r, &mut paths)?;
    }
    paths.sort();
    paths.dedup();
    let mut files = Vec::new();
    for p in &paths {
        let shown = p.to_string_lossy().replace('\\', "/");
        let shown = shown.trim_start_matches("./").to_owned();
        if shard.is_some_and(|s| !s.contains(&shown)) {
            continue;
        }
        files.push(TestFile {
            code: std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?,
            path: shown,
        });
    }
    if files.is_empty() && shard.is_none() {
        bail!("no *.test.js files found under {}", roots[0].display());
    }

    let coll_dir = args.collection.clone().or_else(|| {
        let first = &roots[0];
        let start = if first.is_dir() {
            first.as_path()
        } else {
            first.parent().unwrap_or(Path::new("."))
        };
        find_collection_root(start)
    });
    let collection = match &coll_dir {
        Some(d) => load_collection(d)?,
        None => rigel_engine::codefirst::empty_collection(),
    };
    let environment = match &args.environment {
        Some(sel) => {
            let mut e = pick_env(&collection, sel)?;
            fill_secrets(&mut e, true);
            Some(e)
        }
        None => None,
    };
    let mut overrides = VarMap::new();
    for kv in &args.env_vars {
        let (k, v) = kv
            .split_once('=')
            .with_context(|| format!("expected KEY=VALUE, got {kv:?}"))?;
        overrides.insert(k.to_owned(), v.to_owned());
    }
    let mut collection_overrides = VarMap::new();
    for v in collection
        .meta
        .variables
        .iter()
        .filter(|v| v.secret && v.value.is_empty())
    {
        if let Ok(val) = std::env::var(secret_env_name(None, &v.key)) {
            collection_overrides.insert(v.key.clone(), val);
        }
    }
    let opts = RunOptions {
        environment: environment.clone(),
        environment_overrides: overrides,
        collection_overrides,
        script_limits: Limits {
            timeout: Duration::from_millis(args.timeout_script),
            // `rigel.send` is not counted; this only bounds `pm.sendRequest`.
            max_sends: 1000,
            ..Default::default()
        },
        base_dir: coll_dir.clone().unwrap_or_else(|| PathBuf::from(".")),
        parallel: args.parallel.unwrap_or(1),
        ..RunOptions::default()
    };

    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let printer = report::CliPrinter {
        color,
        verbose: args.verbose,
    };
    let show_cli = !json && args.reporters.contains(&Reporter::Cli);
    if show_cli {
        printer.header(
            &format!("{} tests", collection.meta.name),
            environment.as_ref().map(|e| e.name.as_str()),
        );
    }
    let runner = Runner::new(
        HttpClient::new(args.timeout_request.map(Duration::from_millis)),
        Engines::default(),
    );
    let summary = runner
        .run_test_files(&collection, &files, &opts, args.grep.as_deref(), |r| {
            if show_cli {
                printer.result(r);
            }
        })
        .await;
    if show_cli {
        printer.summary(&summary);
    }
    let write = |reporter: Reporter, path: &Path, text: Result<String>| -> Result<()> {
        if args.reporters.contains(&reporter) {
            std::fs::write(path, text?).with_context(|| format!("writing {}", path.display()))?;
        }
        Ok(())
    };
    write(
        Reporter::Json,
        &args.report_json,
        serde_json::to_string_pretty(&summary).map_err(Into::into),
    )?;
    write(Reporter::Junit, &args.report_junit, report::junit(&summary))?;
    write(
        Reporter::Markdown,
        &args.report_markdown,
        Ok(report_md::markdown(&summary)),
    )?;
    write(
        Reporter::Html,
        &args.report_html,
        Ok(report_html::html(&summary)),
    )?;
    if json {
        json_out::emit("test", summary.success(), &summary, &[]);
    }
    Ok(summary.success())
}
