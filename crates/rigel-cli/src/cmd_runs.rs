//! `rigel runs`: list, show, compare and prune stored run records
//! (`<collection>/.rigel/runs/`).

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use rigel_engine::run_store::{self, Retention, RunMeta};
use rigel_script::TestStatus;

#[derive(clap::Args)]
pub struct RunsArgs {
    /// Collection directory.
    #[arg(short = 'C', long, default_value = ".", global = true)]
    collection: PathBuf,
    #[command(subcommand)]
    command: RunsCommand,
}

#[derive(clap::Subcommand)]
enum RunsCommand {
    /// List stored runs, newest first.
    List {
        /// Only runs of this saved configuration.
        #[arg(long)]
        config: Option<String>,
        /// Most runs to list.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Show one run: totals, failures and the slowest requests.
    Show {
        /// Run id (as printed by `rigel runs list`); `latest` is the newest.
        id: String,
    },
    /// Compare two runs: newly failing, fixed, timing changes.
    Compare {
        /// Older run id.
        a: String,
        /// Newer run id (`latest` works).
        b: String,
    },
    /// Delete old records (and save the setting).
    Prune {
        /// Keep the newest N records.
        #[arg(long)]
        keep: Option<usize>,
        /// Delete records older than N days.
        #[arg(long)]
        days: Option<u64>,
    },
}

fn resolve(root: &std::path::Path, id: &str) -> Result<String> {
    let ids = run_store::list_ids(root);
    if id == "latest" {
        return ids.into_iter().next().context("no stored runs");
    }
    if ids.iter().any(|i| i == id) {
        return Ok(id.to_owned());
    }
    let hits: Vec<&String> = ids.iter().filter(|i| i.contains(id)).collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!("no run matching {id:?}"),
        _ => bail!("{id:?} matches {} runs; use a longer id", hits.len()),
    }
}

fn row(m: &RunMeta) -> String {
    format!(
        "{}  {}  {:<14} {:<10} {:>4} req {:>3} failed {:>6} ms  {}",
        m.id,
        if m.success { "pass" } else { "FAIL" },
        m.config.as_deref().unwrap_or("-"),
        m.environment.as_deref().unwrap_or("-"),
        m.requests,
        m.requests_failed,
        m.duration_ms,
        run_store::format_time(m.started_ms),
    )
}

/// Entry point for `rigel runs`.
pub fn run(args: RunsArgs, json: bool) -> Result<bool> {
    let root = args.collection;
    match args.command {
        RunsCommand::List { config, limit } => {
            let runs = run_store::list_runs(&root, config.as_deref(), limit);
            if json {
                crate::json_out::emit("runs", true, &serde_json::json!({ "runs": runs }), &[]);
            } else if runs.is_empty() {
                println!("No stored runs. Run with --save-results or --config to record one.");
            } else {
                for m in &runs {
                    println!("{}", row(m));
                }
            }
            Ok(true)
        }
        RunsCommand::Show { id } => {
            let id = resolve(&root, &id)?;
            let meta = run_store::read_meta(&root, &id)?;
            let summary = run_store::load_summary(&root, &id)?;
            let failures: Vec<serde_json::Value> = summary
                .results
                .iter()
                .filter(|r| r.failed())
                .map(|r| {
                    serde_json::json!({
                        "request": r.path,
                        "iteration": r.iteration,
                        "status": r.status,
                        "error": r.error,
                        "failed_tests": r.tests.iter()
                            .filter(|t| t.status == TestStatus::Failed)
                            .map(|t| serde_json::json!({"name": t.name, "error": t.error}))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect();
            let mut slow: Vec<_> = summary.results.iter().collect();
            slow.sort_by_key(|r| std::cmp::Reverse(r.time_ms));
            slow.truncate(5);
            if json {
                let slowest: Vec<_> = slow
                    .iter()
                    .map(|r| serde_json::json!({"request": r.path, "time_ms": r.time_ms}))
                    .collect();
                crate::json_out::emit(
                    "runs",
                    meta.success,
                    &serde_json::json!({
                        "meta": meta,
                        "failures": failures,
                        "slowest": slowest,
                        "dir": run_store::runs_dir(&root).join(&id),
                    }),
                    &[],
                );
            } else {
                println!("{}", row(&meta));
                println!(
                    "  seed {}, files in {}",
                    meta.seed,
                    run_store::runs_dir(&root).join(&id).display()
                );
                println!(
                    "  assertions: {} passed, {} failed; flaky requests: {}",
                    meta.tests_passed, meta.tests_failed, meta.flaky
                );
                for f in &failures {
                    println!("  FAIL {}", f["request"].as_str().unwrap_or(""));
                    if let Some(e) = f["error"].as_str() {
                        println!("       {e}");
                    }
                    for t in f["failed_tests"].as_array().into_iter().flatten() {
                        println!(
                            "       {}: {}",
                            t["name"].as_str().unwrap_or(""),
                            t["error"].as_str().unwrap_or("")
                        );
                    }
                }
                println!("  slowest:");
                for r in &slow {
                    println!("    {:>6} ms  {}", r.time_ms, r.path);
                }
            }
            Ok(meta.success)
        }
        RunsCommand::Compare { a, b } => {
            let (a, b) = (resolve(&root, &a)?, resolve(&root, &b)?);
            let c = run_store::compare(
                &run_store::load_summary(&root, &a)?,
                &run_store::load_summary(&root, &b)?,
            );
            let regressed = !c.newly_failing.is_empty();
            if json {
                crate::json_out::emit(
                    "runs",
                    !regressed,
                    &serde_json::json!({ "a": a, "b": b, "comparison": c }),
                    &[],
                );
            } else {
                println!("{a}  ->  {b}");
                let list = |title: &str, v: &[run_store::TestChange]| {
                    println!("{title}: {}", v.len());
                    for t in v {
                        println!("  {} :: {}", t.request, t.test);
                    }
                };
                list("Newly failing", &c.newly_failing);
                list("Fixed", &c.fixed);
                list("Still failing", &c.still_failing);
                list("Added", &c.added);
                list("Removed", &c.removed);
                println!("Duration: {} ms -> {} ms", c.duration_ms.0, c.duration_ms.1);
                println!("Biggest timing changes:");
                for t in c.timings.iter().take(5) {
                    println!(
                        "  {:+} ms  {} ({} -> {})",
                        t.delta(),
                        t.request,
                        t.a_ms,
                        t.b_ms
                    );
                }
            }
            Ok(!regressed)
        }
        RunsCommand::Prune { keep, days } => {
            if keep.is_some() || days.is_some() {
                let r = Retention {
                    keep_last: keep,
                    max_age_days: days,
                };
                run_store::save_retention(&root, r)?;
            }
            let removed =
                run_store::prune(&root, run_store::load_retention(&root), run_store::now_ms())?;
            if json {
                crate::json_out::emit(
                    "runs",
                    true,
                    &serde_json::json!({ "removed": removed }),
                    &[],
                );
            } else {
                println!("Removed {} run(s).", removed.len());
            }
            Ok(true)
        }
    }
}
