//! `rigel clone | pull | status | push | repos`: git + GitHub integration.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rigel_vcs::github::{self, RepoFilter};
use rigel_vcs::{
    ChangeKind, ChangeSummary, CloneOpts, CollectionKind, PullOpts, PullResult, Repo, Strategy,
    discover, expand_repo_url,
};

#[derive(clap::Args)]
pub struct CloneArgs {
    /// Repository URL or `owner/repo` (GitHub shorthand).
    pub url: String,
    /// Directory to clone into (default: the repository name).
    pub dir: Option<PathBuf>,
    /// Branch to check out.
    #[arg(long)]
    pub branch: Option<String>,
    /// Shallow clone with this many commits.
    #[arg(long)]
    pub depth: Option<u32>,
}

#[derive(clap::Args)]
pub struct PullArgs {
    /// Repository directory.
    #[arg(default_value = ".")]
    pub dir: PathBuf,
    /// Stash local changes, pull, then re-apply them.
    #[arg(long)]
    pub autostash: bool,
    /// If the branches diverged, rebase local commits onto upstream.
    #[arg(long, conflicts_with = "merge")]
    pub rebase: bool,
    /// If the branches diverged, create a merge commit.
    #[arg(long)]
    pub merge: bool,
}

#[derive(clap::Args)]
pub struct StatusArgs {
    /// Repository directory.
    #[arg(default_value = ".")]
    pub dir: PathBuf,
}

#[derive(clap::Args)]
pub struct PushArgs {
    /// Repository directory.
    #[arg(default_value = ".")]
    pub dir: PathBuf,
    /// Commit message (commits all local changes first).
    #[arg(short, long)]
    pub message: Option<String>,
    /// Create this branch, push it, and print the pull request URL.
    #[arg(long)]
    pub branch: Option<String>,
}

#[derive(clap::Args)]
pub struct ReposArgs {
    /// Only this organization's repositories.
    #[arg(long)]
    pub org: Option<String>,
    /// GitHub API base URL (GitHub Enterprise: https://ghe.corp/api/v3).
    #[arg(long, default_value = github::DEFAULT_API_URL)]
    pub github_url: String,
    /// Filter by name substring.
    #[arg(long)]
    pub filter: Option<String>,
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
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
    for w in &s.warnings {
        eprintln!("warning: {w}");
    }
}

pub async fn clone(args: CloneArgs) -> Result<()> {
    let url = expand_repo_url(&args.url);
    let dir = args.dir.unwrap_or_else(|| {
        let last = url
            .trim_end_matches('/')
            .rsplit(['/', ':'])
            .next()
            .unwrap_or("repo");
        PathBuf::from(last.trim_end_matches(".git"))
    });
    let opts = CloneOpts {
        branch: args.branch,
        depth: args.depth,
    };
    let d = dir.clone();
    let repo = blocking(move || Ok(rigel_vcs::clone(&url, &d, &opts)?)).await?;
    println!("Cloned into {}", repo.root().display());
    let root = repo.root().to_owned();
    let found = blocking({
        let root = root.clone();
        move || Ok(discover(&root)?)
    })
    .await?;
    if found.is_empty() {
        println!("No collections found.");
        return Ok(());
    }
    println!("Found:");
    for f in &found {
        let kind = match f.kind {
            CollectionKind::Rigel => "rigel  ",
            CollectionKind::Postman => "postman",
            CollectionKind::OpenApi => "openapi",
        };
        println!("  {kind}  {}  ({})", f.path, f.name);
    }
    if std::io::stdin().is_terminal() {
        for f in found.iter().filter(|f| f.kind == CollectionKind::Postman) {
            offer_import(&root, &f.path, &f.name)?;
        }
    }
    Ok(())
}

fn offer_import(root: &Path, rel: &str, name: &str) -> Result<()> {
    let slug = rigel_model::fs::slugify(name);
    let out = root.join(if slug.is_empty() { "imported" } else { &slug });
    print!(
        "Import Postman collection {rel} into {}? [y/N] ",
        out.display()
    );
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if !line.trim().eq_ignore_ascii_case("y") {
        return Ok(());
    }
    if out.join(rigel_model::fs::COLLECTION_FILE).exists() {
        bail!("{} already contains a collection", out.display());
    }
    let text = std::fs::read_to_string(root.join(rel)).with_context(|| format!("reading {rel}"))?;
    let imported = rigel_import::import(&text, Some("postman"))?;
    rigel_model::project::save_collection_in_project(&out, &imported.collection)?;
    println!("Imported into {}", out.display());
    for w in &imported.warnings {
        eprintln!("warning: {w}");
    }
    Ok(())
}

pub async fn pull(args: PullArgs) -> Result<bool> {
    let opts = PullOpts {
        autostash: args.autostash,
    };
    let (dir, rebase, merge) = (args.dir, args.rebase, args.merge);
    blocking(move || {
        let repo = Repo::open(&dir)?;
        match repo.pull(opts)? {
            PullResult::UpToDate => {
                println!("Already up to date.");
                Ok(true)
            }
            PullResult::Updated {
                commits,
                changes,
                stashed,
                stash_conflict,
            } => {
                println!("Updated ({commits} new commit(s)).");
                print_changes(&changes);
                if stash_conflict {
                    eprintln!(
                        "warning: re-applying your stashed changes conflicted; they are \
                         kept in `git stash`"
                    );
                } else if stashed {
                    println!("Local changes were stashed and re-applied.");
                }
                Ok(true)
            }
            PullResult::Diverged {
                ahead,
                behind,
                incoming,
            } => {
                println!("Diverged: {ahead} local commit(s), {behind} upstream commit(s).");
                println!("Incoming changes:");
                print_changes(&incoming);
                if rebase || merge {
                    let strategy = if rebase {
                        Strategy::Rebase
                    } else {
                        Strategy::Merge
                    };
                    repo.integrate(strategy)?;
                    println!("Integrated upstream changes.");
                    Ok(true)
                } else {
                    println!("Re-run with --rebase or --merge to integrate.");
                    Ok(false)
                }
            }
        }
    })
    .await
}

pub async fn status(args: StatusArgs) -> Result<()> {
    blocking(move || {
        let st = Repo::open(&args.dir)?.status()?;
        let branch = st.branch.as_deref().unwrap_or("(detached)");
        print!("On {branch}");
        if let Some(up) = &st.upstream {
            print!(" (upstream {up}: {} ahead, {} behind)", st.ahead, st.behind);
        }
        println!();
        if st.is_clean() {
            println!("Nothing to commit, working tree clean.");
        }
        let sym = |k: ChangeKind| match k {
            ChangeKind::Added => "A",
            ChangeKind::Modified => "M",
            ChangeKind::Deleted => "D",
            ChangeKind::Renamed => "R",
            ChangeKind::Untracked => "?",
            ChangeKind::Conflicted => "U",
        };
        for c in &st.collections {
            println!("{}:", c.collection);
            for f in &c.files {
                println!("  {} {}", sym(f.kind), f.path);
            }
        }
        if !st.other.is_empty() {
            println!("other files:");
            for f in &st.other {
                println!("  {} {}", sym(f.kind), f.path);
            }
        }
        Ok(())
    })
    .await
}

pub async fn push(args: PushArgs) -> Result<()> {
    blocking(move || {
        let repo = Repo::open(&args.dir)?;
        let dirty = !repo.status()?.is_clean();
        if let Some(b) = &args.branch
            && repo.current_branch().as_deref() != Some(b.as_str())
        {
            repo.create_branch(b)?;
            println!("Created branch {b}");
        }
        if dirty {
            let msg = args
                .message
                .as_deref()
                .context("you have local changes; pass -m \"message\" to commit them")?;
            let id = repo.commit(msg, None)?;
            println!("Committed {}", &id[..id.len().min(10)]);
        }
        let has_upstream = repo.status()?.upstream.is_some();
        let r = repo.push(args.branch.is_some() || !has_upstream)?;
        println!("Pushed {}", r.branch);
        if let Some(url) = r.pull_request_url {
            println!("Open a pull request: {url}");
        }
        Ok(())
    })
    .await
}

pub async fn repos(args: ReposArgs) -> Result<()> {
    let token = github::resolve_token()
        .context("no GitHub token: set GITHUB_TOKEN or GH_TOKEN, or log in with `gh auth login`")?;
    let list = github::list_repos(
        &token,
        &args.github_url,
        &RepoFilter {
            org: args.org,
            query: args.filter,
        },
    )
    .await?;
    for r in &list {
        let vis = if r.private { "private" } else { "public " };
        println!(
            "{vis}  {}  {}",
            r.full_name,
            r.description.as_deref().unwrap_or("")
        );
    }
    eprintln!(
        "{} repositories. (Not marked: which contain Rigel/Postman collections; \
         run `rigel clone <repo>` to discover them.)",
        list.len()
    );
    Ok(())
}
