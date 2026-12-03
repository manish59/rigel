//! `rigel runs`: list, show, compare, diff, baseline and prune stored run
//! records (`<collection>/.rigel/runs/`).

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use rigel_engine::run_store::baseline::{self, BaselineDiff};
use rigel_engine::run_store::diff::{ChangeKind, Presence, RequestDiff, RunDiff};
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
    /// Diff the stored responses of two runs field by field (status, headers,
    /// JSON body paths), honoring `runs/diff.toml`. Exit 1 when they differ.
    Diff {
        /// Older run id; `baseline` is the newer run's pinned baseline.
        a: String,
        /// Newer run id (`latest` works).
        #[arg(default_value = "latest")]
        b: String,
        /// Also list requests that did not change.
        #[arg(long)]
        all: bool,
    },
    /// Pin a run as the baseline of its configuration, or list the pins.
    Baseline {
        /// Run id to pin (`latest` works). Without it, list the pins.
        run: Option<String>,
        /// Remove the pin of `--config` (or of runs without a configuration).
        #[arg(long, conflicts_with = "run")]
        clear: bool,
        /// Configuration whose pin `--clear` removes.
        #[arg(long, requires = "clear")]
        config: Option<String>,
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

fn short(v: &Option<serde_json::Value>) -> String {
    let Some(v) = v else {
        return "(none)".to_owned();
    };
    let s = v.to_string();
    if s.chars().count() <= 120 {
        return s;
    }
    let head: String = s.chars().take(117).collect();
    format!("{head}...")
}

fn print_request(r: &RequestDiff) {
    let what = match r.presence {
        Presence::Added => " (only in the newer run)",
        Presence::Removed => " (only in the older run)",
        Presence::Both => "",
    };
    println!(
        "{}  {}  {} change(s){what}  ({} ms -> {} ms)",
        r.label,
        r.method,
        r.change_count(),
        r.time_ms.0,
        r.time_ms.1
    );
    if let Some((a, b)) = r.status {
        let s = |x: Option<u16>| x.map_or("(no response)".to_owned(), |c| c.to_string());
        println!("  status {} -> {}", s(a), s(b));
    }
    for h in &r.headers {
        println!(
            "  header {}: {} -> {}",
            h.name,
            h.old.as_deref().unwrap_or("(none)"),
            h.new.as_deref().unwrap_or("(none)")
        );
    }
    for c in &r.body {
        match c.kind {
            ChangeKind::Added => println!("  + {}: {}", c.path, short(&c.new)),
            ChangeKind::Removed => println!("  - {}: {}", c.path, short(&c.old)),
            ChangeKind::Changed => {
                println!("  ~ {}: {} -> {}", c.path, short(&c.old), short(&c.new))
            }
        }
    }
    if r.more {
        println!("  ... more body changes not listed");
    }
    for n in &r.notes {
        println!("  note: {n}");
    }
}

fn print_diff(d: &RunDiff, all: bool) {
    println!("{}  ->  {}", d.a, d.b);
    println!(
        "{} of {} request(s) differ ({} change(s))",
        d.differing(),
        d.requests.len(),
        d.change_count()
    );
    for r in d.requests.iter().filter(|r| all || r.differs()) {
        println!();
        print_request(r);
    }
}

/// Print a run's diff against its baseline (after `rigel run`).
pub fn print_baseline(d: &BaselineDiff) {
    let n = d.differing();
    if n == 0 {
        eprintln!("baseline {}: no differences", d.baseline);
        return;
    }
    eprintln!(
        "baseline {}: {n} request(s) differ (rigel runs diff {} {})",
        d.baseline, d.baseline, d.diff.b
    );
    for r in d.diff.changed() {
        eprintln!("  {}: {} change(s)", r.label, r.change_count());
    }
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
        RunsCommand::Diff { a, b, all } => {
            let b = resolve(&root, &b)?;
            let a = if a == "baseline" {
                let meta = run_store::read_meta(&root, &b)?;
                baseline::baseline_for(&root, meta.config.as_deref()).with_context(|| {
                    format!(
                        "no baseline pinned for {}",
                        baseline::config_key(meta.config.as_deref())
                    )
                })?
            } else {
                resolve(&root, &a)?
            };
            let d = run_store::diff::diff_runs(&root, &a, &b)?;
            let same = d.differing() == 0;
            if json {
                let requests: Vec<&RequestDiff> =
                    d.requests.iter().filter(|r| all || r.differs()).collect();
                crate::json_out::emit(
                    "runs",
                    same,
                    &serde_json::json!({
                        "a": d.a,
                        "b": d.b,
                        "requests_compared": d.requests.len(),
                        "differing": d.differing(),
                        "changes": d.change_count(),
                        "requests": requests,
                    }),
                    &[],
                );
            } else {
                print_diff(&d, all);
            }
            Ok(same)
        }
        RunsCommand::Baseline { run, clear, config } => {
            if clear {
                let had = baseline::unpin_baseline(&root, config.as_deref())?;
                let key = baseline::config_key(config.as_deref());
                if json {
                    crate::json_out::emit(
                        "runs",
                        true,
                        &serde_json::json!({ "cleared": had, "config": key }),
                        &[],
                    );
                } else if had {
                    println!("Removed the baseline of {key}.");
                } else {
                    println!("No baseline pinned for {key}.");
                }
                return Ok(true);
            }
            if let Some(run) = run {
                let id = resolve(&root, &run)?;
                let key = baseline::pin_baseline(&root, &id)?;
                if json {
                    crate::json_out::emit(
                        "runs",
                        true,
                        &serde_json::json!({ "pinned": id, "config": key }),
                        &[],
                    );
                } else {
                    println!("Pinned {id} as the baseline of {key}.");
                }
                return Ok(true);
            }
            let pins = baseline::load_baselines(&root).pins;
            if json {
                crate::json_out::emit("runs", true, &serde_json::json!({ "baselines": pins }), &[]);
            } else if pins.is_empty() {
                println!("No baselines pinned. Pin a good run with `rigel runs baseline <run>`.");
            } else {
                for (cfg, p) in &pins {
                    println!(
                        "{cfg:<20} {}  (pinned {})",
                        p.run,
                        run_store::format_time(p.pinned_ms)
                    );
                }
            }
            Ok(true)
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
