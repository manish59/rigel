//! `rigel git`: status, request-level diff, pull, merge with per-field conflict
//! resolution, and pull request review for GitHub, GitLab, Bitbucket and Azure DevOps.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use rigel_vcs::provider::{
    AnyProvider, NewPr, PrFilter, Provider, ProviderKind, RepoRef, overall_state,
};
use rigel_vcs::{
    ChangeKind, ChangeSummary, MergeOutcome, PullResult, Repo, Resolution, Status, review,
};
use serde_json::{Value, json};

use crate::json_out;

/// Arguments of `rigel git`.
#[derive(Args)]
pub struct GitArgs {
    /// Repository directory.
    #[arg(short = 'C', long, default_value = ".", global = true)]
    dir: PathBuf,
    #[command(subcommand)]
    command: GitCommand,
}

#[derive(Subcommand)]
enum GitCommand {
    /// Changed files grouped by collection, branch, ahead/behind and merge state.
    Status,
    /// Request-level diff: the working tree against HEAD, or `--from` against `--to`.
    Diff {
        /// Older revision (branch, tag or commit).
        #[arg(long, requires = "to")]
        from: Option<String>,
        /// Newer revision.
        #[arg(long, requires = "from")]
        to: Option<String>,
    },
    /// Fetch and merge the upstream branch; conflicts are listed per field.
    Pull,
    /// Merge a branch; conflicts are listed per field.
    Merge {
        /// Branch to merge into the current one.
        #[arg(required_unless_present_any = ["continue_merge", "abort"])]
        branch: Option<String>,
        /// Commit the merge after every conflict is resolved.
        #[arg(long = "continue", conflicts_with_all = ["branch", "abort"])]
        continue_merge: bool,
        /// Abandon the merge in progress.
        #[arg(long, conflicts_with = "branch")]
        abort: bool,
    },
    /// List the unresolved conflicts of the merge in progress.
    Conflicts,
    /// Resolve one conflict: take a side, or give a value.
    Resolve {
        /// File relative to the repository root.
        file: String,
        /// Field as printed by `conflicts` (omit for a whole-file conflict).
        #[arg(long, default_value = "")]
        field: String,
        /// Which side to keep.
        #[arg(long, value_enum, conflicts_with = "value")]
        take: Option<Side>,
        /// A custom value as JSON (a string for a whole-file conflict).
        #[arg(long)]
        value: Option<String>,
    },
    /// Pull requests (merge requests on GitLab).
    Pr(PrArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum Side {
    Ours,
    Theirs,
    Base,
}

#[derive(Args)]
struct PrArgs {
    /// Hosting provider (default: guessed from the `origin` remote).
    #[arg(long, value_parser = clap::value_parser!(ProviderKindArg), global = true)]
    provider: Option<ProviderKindArg>,
    /// API base URL for GitHub Enterprise, self-managed GitLab or Azure DevOps Server.
    #[arg(long, global = true)]
    api_url: Option<String>,
    /// Repository as `owner/name` (Azure: `org/project/name`), instead of the `origin` remote.
    #[arg(long, global = true)]
    repo: Option<String>,
    #[command(subcommand)]
    command: PrCommand,
}

#[derive(Clone, Copy)]
struct ProviderKindArg(ProviderKind);

impl std::str::FromStr for ProviderKindArg {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        s.parse::<ProviderKind>()
            .map(Self)
            .map_err(|e| e.to_string())
    }
}

#[derive(Subcommand)]
enum PrCommand {
    /// List pull requests.
    List {
        /// Which pull requests.
        #[arg(long, value_enum, default_value = "open")]
        state: StateArg,
    },
    /// Review one pull request: changed requests, comments per file, checks.
    Show {
        /// Pull request number.
        number: u64,
        /// Skip fetching the branches and the request-level diff.
        #[arg(long)]
        no_diff: bool,
    },
    /// Open a pull request from the current branch (push it first with `rigel push`).
    Create {
        /// Title.
        #[arg(long)]
        title: String,
        /// Description.
        #[arg(long, default_value = "")]
        body: String,
        /// Branch to merge into (default: the repository's default branch).
        #[arg(long)]
        base: Option<String>,
        /// Branch with the changes (default: the current branch).
        #[arg(long)]
        head: Option<String>,
        /// Open as a draft.
        #[arg(long)]
        draft: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum StateArg {
    Open,
    Closed,
    All,
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}

fn out(json: bool, human: impl FnOnce(), data: Value, ok: bool, warnings: &[String]) -> bool {
    if json {
        json_out::emit("git", ok, &data, warnings);
    } else {
        human();
        for w in warnings {
            eprintln!("warning: {w}");
        }
    }
    ok
}

/// Run `rigel git`; `Ok(false)` means conflicts remain (exit code 1).
pub async fn run(args: GitArgs, json: bool) -> Result<bool> {
    let dir = args.dir;
    let repo = {
        let d = dir.clone();
        blocking(move || Ok(Repo::open(&d)?)).await?
    };
    match args.command {
        GitCommand::Status => status(repo, json).await,
        GitCommand::Diff { from, to } => diff(repo, from, to, json).await,
        GitCommand::Pull => pull(repo, json).await,
        GitCommand::Merge {
            branch,
            continue_merge,
            abort,
        } => merge(repo, branch, continue_merge, abort, json).await,
        GitCommand::Conflicts => {
            let list = blocking({
                let repo = repo.clone();
                move || Ok(repo.conflicts()?)
            })
            .await?;
            let ok = list.is_empty();
            Ok(out(
                json,
                || print_conflicts(&list),
                json!({ "conflicts": list }),
                ok,
                &[],
            ))
        }
        GitCommand::Resolve {
            file,
            field,
            take,
            value,
        } => {
            let how = match (take, value) {
                (Some(Side::Ours), _) => Resolution::Ours,
                (Some(Side::Theirs), _) => Resolution::Theirs,
                (Some(Side::Base), _) => Resolution::Base,
                (None, Some(v)) => {
                    Resolution::Custom(serde_json::from_str(&v).unwrap_or(Value::String(v)))
                }
                (None, None) => bail!("give --take ours|theirs|base or --value <json>"),
            };
            let r = blocking(move || Ok(repo.resolve_conflict(&file, &field, how)?)).await?;
            Ok(out(
                json,
                || {
                    if r.file_resolved {
                        println!("{}: resolved and staged", r.file);
                    } else {
                        println!("{}: {} conflict(s) left", r.file, r.remaining.len());
                        print_conflicts(&r.remaining);
                    }
                    if r.merge_ready {
                        println!("All conflicts resolved. Run `rigel git merge --continue`.");
                    }
                },
                serde_json::to_value(&r)?,
                true,
                &[],
            ))
        }
        GitCommand::Pr(p) => pr(repo, p, json).await,
    }
}

fn kind_str(k: ChangeKind) -> &'static str {
    match k {
        ChangeKind::Added => "added",
        ChangeKind::Modified => "modified",
        ChangeKind::Deleted => "deleted",
        ChangeKind::Renamed => "renamed",
        ChangeKind::Untracked => "untracked",
        ChangeKind::Conflicted => "conflicted",
    }
}

fn status_json(st: &Status, merging: bool) -> Value {
    let mut files = Vec::new();
    for c in &st.collections {
        for f in &c.files {
            files.push(
                json!({"path": f.path, "change": kind_str(f.kind), "collection": c.collection}),
            );
        }
    }
    for f in &st.other {
        files.push(json!({"path": f.path, "change": kind_str(f.kind), "collection": null}));
    }
    json!({
        "branch": st.branch, "upstream": st.upstream, "ahead": st.ahead, "behind": st.behind,
        "clean": st.is_clean(), "merging": merging, "files": files,
    })
}

async fn status(repo: Repo, json: bool) -> Result<bool> {
    let (st, merging) = blocking(move || Ok((repo.status()?, repo.merge_in_progress()))).await?;
    Ok(out(
        json,
        || {
            let branch = st.branch.as_deref().unwrap_or("(detached)");
            print!("On {branch}");
            if let Some(u) = &st.upstream {
                print!(" (tracking {u}: {} ahead, {} behind)", st.ahead, st.behind);
            }
            println!();
            if merging {
                println!(
                    "A merge is in progress: `rigel git conflicts`, then `rigel git merge --continue`."
                );
            }
            if st.is_clean() {
                println!("Nothing to commit.");
            }
            for c in &st.collections {
                println!("{}:", c.collection);
                for f in &c.files {
                    println!("  {:<10} {}", kind_str(f.kind), f.path);
                }
            }
            for f in &st.other {
                println!("  {:<10} {}", kind_str(f.kind), f.path);
            }
        },
        status_json(&st, merging),
        true,
        &[],
    ))
}

fn print_changes(s: &ChangeSummary) {
    if s.is_empty() {
        println!("No request-level changes.");
    }
    for c in &s.collections {
        println!("{}:", c.collection);
        for r in &c.added {
            println!("  + {} {} ({})", r.method, r.name, r.path);
        }
        for r in &c.removed {
            println!("  - {} {} ({})", r.method, r.name, r.path);
        }
        for m in &c.modified {
            println!(
                "  ~ {} {} ({}) [{}]",
                m.request.method,
                m.request.name,
                m.request.path,
                m.fields.join(", ")
            );
        }
        for r in &c.renamed {
            println!("  > {} -> {}", r.from, r.to);
        }
        if c.settings_changed {
            println!("  ~ collection settings/variables/environments");
        }
    }
}

async fn diff(repo: Repo, from: Option<String>, to: Option<String>, json: bool) -> Result<bool> {
    let summary = blocking(move || match (from, to) {
        (Some(a), Some(b)) => Ok(repo.diff_revs(&a, &b)?),
        _ => {
            let st = repo.status()?;
            let paths: Vec<PathBuf> = st
                .collections
                .iter()
                .flat_map(|c| &c.files)
                .chain(&st.other)
                .map(|f| PathBuf::from(&f.path))
                .collect();
            Ok(rigel_vcs::publish::pending_summary(&repo, &paths)?)
        }
    })
    .await?;
    Ok(out(
        json,
        || print_changes(&summary),
        serde_json::to_value(&summary)?,
        true,
        &summary.warnings,
    ))
}

fn print_conflicts(list: &[rigel_vcs::Conflict]) {
    let show = |v: &Option<Value>| match v {
        None => "(absent)".to_owned(),
        Some(Value::String(s)) if s.len() > 60 || s.contains('\n') => {
            format!("{:?}...", s.chars().take(40).collect::<String>())
        }
        Some(v) => v.to_string(),
    };
    for c in list {
        let field = if c.field.is_empty() {
            "(whole file)"
        } else {
            &c.field
        };
        println!("{} :: {field}", c.file);
        println!("    base:   {}", show(&c.base));
        println!("    ours:   {}", show(&c.ours));
        println!("    theirs: {}", show(&c.theirs));
    }
    if !list.is_empty() {
        println!("Resolve with: rigel git resolve <file> --field <field> --take ours|theirs");
    }
}

fn report_merge(outcome: &MergeOutcome, json: bool) -> bool {
    let ok = !matches!(outcome, MergeOutcome::Conflicted { .. });
    let data = serde_json::to_value(outcome).unwrap_or(Value::Null);
    out(
        json,
        || match outcome {
            MergeOutcome::UpToDate => println!("Already up to date."),
            MergeOutcome::Merged {
                commit,
                auto_resolved,
            } => {
                println!("Merged ({}).", &commit[..commit.len().min(10)]);
                for f in auto_resolved {
                    println!("  auto-merged field by field: {f}");
                }
            }
            MergeOutcome::Conflicted {
                conflicts,
                auto_resolved,
            } => {
                for f in auto_resolved {
                    println!("auto-merged field by field: {f}");
                }
                println!("{} conflict(s):", conflicts.len());
                print_conflicts(conflicts);
            }
        },
        data,
        ok,
        &[],
    )
}

async fn pull(repo: Repo, json: bool) -> Result<bool> {
    // Fast-forwards keep the nicer request-level summary; diverged branches merge.
    let first = blocking({
        let repo = repo.clone();
        move || Ok(repo.pull(rigel_vcs::PullOpts::default())?)
    })
    .await?;
    match first {
        PullResult::UpToDate => Ok(report_merge(&MergeOutcome::UpToDate, json)),
        PullResult::Updated {
            commits, changes, ..
        } => Ok(out(
            json,
            || {
                println!("Fast-forwarded {commits} commit(s).");
                print_changes(&changes);
            },
            json!({"result": "fast_forward", "commits": commits, "changes": changes}),
            true,
            &changes.warnings,
        )),
        PullResult::Diverged { .. } => {
            let outcome = blocking(move || Ok(repo.merge_upstream_fetched()?)).await?;
            Ok(report_merge(&outcome, json))
        }
    }
}

async fn merge(
    repo: Repo,
    branch: Option<String>,
    continue_merge: bool,
    abort: bool,
    json: bool,
) -> Result<bool> {
    if continue_merge {
        let commit = blocking(move || Ok(repo.merge_continue()?)).await?;
        return Ok(out(
            json,
            || println!("Merge committed ({}).", &commit[..commit.len().min(10)]),
            json!({"result": "merged", "commit": commit}),
            true,
            &[],
        ));
    }
    if abort {
        blocking(move || Ok(repo.merge_abort()?)).await?;
        return Ok(out(
            json,
            || println!("Merge aborted."),
            json!({"result": "aborted"}),
            true,
            &[],
        ));
    }
    let branch = branch.context("a branch to merge is required")?;
    let outcome = blocking(move || Ok(repo.merge(&branch)?)).await?;
    Ok(report_merge(&outcome, json))
}

fn resolve_target(
    repo: &Repo,
    provider: Option<ProviderKindArg>,
    repo_arg: Option<&str>,
) -> Result<(ProviderKind, RepoRef)> {
    let remote = repo.remote_url();
    let host = |url: &str| -> Option<String> {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        let rest = rest.split_once('@').map_or(rest, |(_, h)| h);
        rest.split(['/', ':']).next().map(str::to_owned)
    };
    let kind = match (provider, &remote) {
        (Some(p), _) => p.0,
        (None, Some(url)) => host(url)
            .and_then(|h| ProviderKind::detect(&h))
            .context("cannot tell the provider from the origin remote; pass --provider")?,
        (None, None) => bail!("no `origin` remote; pass --provider and --repo"),
    };
    let target = match repo_arg {
        Some(r) => {
            let parts: Vec<&str> = r.split('/').collect();
            match (kind, parts.as_slice()) {
                (ProviderKind::Azure, [org, project, name]) => RepoRef {
                    owner: (*org).to_owned(),
                    name: (*name).to_owned(),
                    project: Some((*project).to_owned()),
                },
                (ProviderKind::Azure, _) => bail!("--repo for Azure DevOps is org/project/name"),
                (_, [.., name]) if parts.len() >= 2 => {
                    RepoRef::new(parts[..parts.len() - 1].join("/"), *name)
                }
                _ => bail!("--repo is owner/name"),
            }
        }
        None => remote
            .as_deref()
            .and_then(|u| RepoRef::from_remote(kind, u))
            .context("cannot read the repository from the origin remote; pass --repo")?,
    };
    Ok((kind, target))
}

async fn pr(repo: Repo, args: PrArgs, json: bool) -> Result<bool> {
    let (kind, target) = resolve_target(&repo, args.provider, args.repo.as_deref())?;
    let provider = AnyProvider::from_env(kind, args.api_url.as_deref())?;
    match args.command {
        PrCommand::List { state } => {
            let filter = match state {
                StateArg::Open => PrFilter::Open,
                StateArg::Closed => PrFilter::Closed,
                StateArg::All => PrFilter::All,
            };
            let prs = provider.list_prs(&target, filter).await?;
            Ok(out(
                json,
                || {
                    if prs.is_empty() {
                        println!("No pull requests.");
                    }
                    for p in &prs {
                        println!(
                            "#{:<5} {:<7} {} -> {}  {}  (@{})",
                            p.number,
                            format!("{:?}", p.state).to_lowercase(),
                            p.source_branch,
                            p.target_branch,
                            p.title,
                            p.author
                        );
                    }
                },
                json!({"provider": kind.name(), "pull_requests": prs}),
                true,
                &[],
            ))
        }
        PrCommand::Show { number, no_diff } => {
            let pr = provider.get_pr(&target, number).await?;
            let comments = provider.pr_comments(&target, number).await?;
            let mut warnings = Vec::new();
            let checks = provider
                .pr_checks(&target, number)
                .await
                .unwrap_or_else(|e| {
                    warnings.push(format!("checks unavailable: {e}"));
                    Vec::new()
                });
            let local = if no_diff {
                None
            } else {
                let (r, p, h) = (repo.clone(), pr.clone(), provider.pr_head_ref(number));
                match blocking(move || Ok(review::local_changes(&r, &p, h.as_deref())?)).await {
                    Ok(l) => Some(l),
                    Err(e) => {
                        warnings.push(format!("local diff failed: {e:#}"));
                        None
                    }
                }
            };
            let rv = review::assemble(pr, comments, checks, local, warnings);
            let w = rv.warnings.clone();
            Ok(out(
                json,
                || print_review(&rv),
                serde_json::to_value(&rv)?,
                true,
                &w,
            ))
        }
        PrCommand::Create {
            title,
            body,
            base,
            head,
            draft,
        } => {
            let head = match head {
                Some(h) => h,
                None => {
                    let r = repo.clone();
                    blocking(move || r.current_branch().context("HEAD is detached; pass --head"))
                        .await?
                }
            };
            let base = match base {
                Some(b) => b,
                None => provider.default_branch(&target).await?,
            };
            let created = provider
                .create_pr(
                    &target,
                    &NewPr {
                        title,
                        body,
                        head,
                        base,
                        draft,
                    },
                )
                .await?;
            Ok(out(
                json,
                || println!("Opened #{}: {}", created.number, created.web_url),
                json!({"provider": kind.name(), "pull_request": created}),
                true,
                &[],
            ))
        }
    }
}

fn print_review(r: &review::PrReview) {
    let p = &r.pr;
    println!(
        "#{} {} [{:?}{}]",
        p.number,
        p.title,
        p.state,
        if p.draft { ", draft" } else { "" }
    );
    println!(
        "{} -> {}  by {}  {}",
        p.source_branch, p.target_branch, p.author, p.web_url
    );
    println!("\nChecks: {:?}", overall_state(&r.checks));
    for c in &r.checks {
        println!("  {:?}  {}", c.state, c.name);
    }
    println!("\nChanged files:");
    for f in &r.files {
        let n = r.comments_by_file.get(&f.path).map_or(0, Vec::len);
        let note = if n > 0 {
            format!("  ({n} comment(s))")
        } else {
            String::new()
        };
        println!("  {:<9} {:<11} {}{note}", f.status, f.kind, f.path);
    }
    println!("\nRequest changes:");
    print_changes(&r.changes);
    if !r.comments_by_file.is_empty() || !r.general_comments.is_empty() {
        println!("\nComments:");
    }
    for (file, list) in &r.comments_by_file {
        for c in list {
            match c.line {
                Some(l) => println!("  {file}:{l} @{}: {}", c.author, c.body),
                None => println!("  {file} @{}: {}", c.author, c.body),
            }
        }
    }
    for c in &r.general_comments {
        println!("  @{}: {}", c.author, c.body);
    }
}
