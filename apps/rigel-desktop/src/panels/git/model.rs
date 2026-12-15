//! Git panel logic: no gpui here, so it is unit-testable with temp repos.
//!
//! Everything blocking (git, disk) is meant to run in `exec::runtime()`'s
//! blocking pool; [`publish_flow`] is async and does that itself.

use std::path::{Path, PathBuf};

use rigel_model::PublishPolicy;
use rigel_vcs::github::{DEFAULT_API_URL, Token};
use rigel_vcs::publish::{
    Decision, Excluded, NewPullRequest, PublishMode, PublishRequest, base_protected, decide,
    execute, git_user, local_branches, open_pull_request, parse_remote, prepare,
};
use rigel_vcs::{ChangeSummary, PullOpts, PullResult, Repo, Strategy, VcsError};

/// One line of a request-level diff, ready to render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    /// `+`, `~`, `-` or `>` (moved).
    pub sign: char,
    /// Text such as `POST Create user` or `GET List users (url)`.
    pub text: String,
    /// Collection it belongs to.
    pub collection: String,
}

/// Flatten a request-level diff into display lines.
pub fn diff_lines(summary: &ChangeSummary) -> Vec<DiffLine> {
    let mut out = Vec::new();
    for c in &summary.collections {
        let mut push = |sign, text: String| {
            out.push(DiffLine {
                sign,
                text,
                collection: c.collection.clone(),
            })
        };
        for r in &c.added {
            push('+', format!("{} {}", r.method, r.name));
        }
        for m in &c.modified {
            push(
                '~',
                format!(
                    "{} {} ({})",
                    m.request.method,
                    m.request.name,
                    m.fields.join(", ")
                ),
            );
        }
        for r in &c.removed {
            push('-', format!("{} {}", r.method, r.name));
        }
        for r in &c.renamed {
            push(
                '>',
                format!(
                    "{} {}: {} to {}",
                    r.request.method, r.request.name, r.from, r.to
                ),
            );
        }
        if c.settings_changed {
            push('~', "folder settings".to_owned());
        }
    }
    out
}

/// What the panel shows about the repository.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// Current branch (`None` when detached).
    pub branch: Option<String>,
    /// Upstream branch.
    pub upstream: Option<String>,
    /// Commits ahead of upstream.
    pub ahead: u32,
    /// Commits behind upstream.
    pub behind: u32,
    /// Local branches, current first.
    pub branches: Vec<String>,
    /// Request-level diff of the publishable local changes.
    pub changes: Vec<DiffLine>,
    /// Number of changed files that will be committed.
    pub file_count: usize,
    /// Changed files that will not be published, with reasons.
    pub excluded: Vec<Excluded>,
    /// Commit message that would be generated.
    pub suggested_message: String,
    /// Publish policy from `[git]`.
    pub policy: PublishPolicy,
    /// Base branch (`[git] base` or the repository default).
    pub base: String,
    /// The folder is not inside a git repository.
    pub not_a_repo: bool,
}

/// Repo-relative directory of the collection at `root` (`.` when it is the repo root).
pub fn collection_dir(repo: &Repo, root: &Path) -> String {
    let root = rigel_model::portable::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let top =
        rigel_model::portable::canonicalize(repo.root()).unwrap_or_else(|_| repo.root().to_owned());
    match root.strip_prefix(&top) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().replace('\\', "/"),
        _ => ".".to_owned(),
    }
}

fn policy_of(root: &Path) -> (PublishPolicy, Option<String>) {
    rigel_model::fs::load_collection(root)
        .map(|c| (c.meta.git.publish, c.meta.git.base))
        .unwrap_or((PublishPolicy::Ask, None))
}

/// Read the repository state for the collection at `root` (blocking).
pub fn load_snapshot(root: &Path) -> Snapshot {
    let repo = match Repo::open(root) {
        Ok(r) => r,
        Err(_) => {
            return Snapshot {
                not_a_repo: true,
                ..Default::default()
            };
        }
    };
    let (policy, base) = policy_of(root);
    let mut snap = Snapshot {
        policy,
        ..Default::default()
    };
    if let Ok(st) = repo.status() {
        snap.branch = st.branch;
        snap.upstream = st.upstream;
        snap.ahead = st.ahead;
        snap.behind = st.behind;
    }
    snap.branches = local_branches(&repo).unwrap_or_default();
    let req = PublishRequest {
        collection: Some(collection_dir(&repo, root)),
        base,
        message: None,
    };
    match prepare(&repo, &req) {
        Ok(plan) => {
            snap.changes = diff_lines(&plan.summary);
            snap.file_count = plan.files.len();
            snap.excluded = plan.excluded;
            snap.suggested_message = plan.message;
            snap.base = plan.base;
        }
        Err(_) => {
            snap.base = req
                .base
                .or_else(|| snap.branch.clone())
                .unwrap_or_else(|| "main".to_owned());
        }
    }
    snap
}

/// Outcome of a pull, for the message area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullReport {
    /// Nothing new.
    UpToDate,
    /// Updated; incoming request diff.
    Updated(Vec<DiffLine>),
    /// Diverged: the user picks rebase or merge.
    Diverged {
        /// Local commits.
        ahead: u32,
        /// Upstream commits.
        behind: u32,
        /// Incoming request diff.
        incoming: Vec<DiffLine>,
    },
}

/// Pull with autostash (blocking).
pub fn pull(root: &Path) -> Result<PullReport, VcsError> {
    let repo = Repo::open(root)?;
    Ok(match repo.pull(PullOpts { autostash: true })? {
        PullResult::UpToDate => PullReport::UpToDate,
        PullResult::Updated { changes, .. } => PullReport::Updated(diff_lines(&changes)),
        PullResult::Diverged {
            ahead,
            behind,
            incoming,
        } => PullReport::Diverged {
            ahead,
            behind,
            incoming: diff_lines(&incoming),
        },
    })
}

/// Resolve a diverged branch (blocking).
pub fn integrate(root: &Path, strategy: Strategy) -> Result<(), VcsError> {
    Repo::open(root)?.integrate(strategy)
}

/// Push the current branch, setting the upstream when it has none (blocking).
pub fn push(root: &Path) -> Result<Option<String>, VcsError> {
    let repo = Repo::open(root)?;
    let has_upstream = repo.status()?.upstream.is_some();
    Ok(repo.push(!has_upstream)?.pull_request_url)
}

/// Commit the publishable files with `message` (generated when blank). Blocking.
pub fn commit(root: &Path, message: &str) -> Result<String, VcsError> {
    let repo = Repo::open(root)?;
    let (_, base) = policy_of(root);
    let plan = prepare(
        &repo,
        &PublishRequest {
            collection: Some(collection_dir(&repo, root)),
            message: Some(message.to_owned()),
            base,
        },
    )?;
    repo.commit(&plan.message, Some(&plan.files))
}

/// Switch to `name`, or create it when `create` (blocking).
pub fn switch_branch(root: &Path, name: &str, create: bool) -> Result<(), VcsError> {
    let repo = Repo::open(root)?;
    if create {
        repo.create_branch(name)
    } else {
        repo.checkout(name)
    }
}

/// Everything the publish flow needs from the environment.
#[derive(Clone)]
pub struct PublishEnv {
    /// GitHub token (`github::resolve_token()`); `None` skips API calls.
    pub token: Option<Token>,
    /// GitHub API base URL.
    pub api_url: String,
}

impl PublishEnv {
    /// Environment from `GITHUB_TOKEN`, `GH_TOKEN` or `gh auth token` (blocking).
    pub fn from_env() -> Self {
        Self {
            token: rigel_vcs::github::resolve_token(),
            api_url: DEFAULT_API_URL.to_owned(),
        }
    }
}

/// Result of [`publish_flow`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishReport {
    /// Policy is `ask`: pick a mode, then call again.
    NeedsChoice {
        /// Message that will be used.
        message: String,
    },
    /// Published.
    Done {
        /// Mode used.
        mode: PublishMode,
        /// Branch pushed.
        branch: String,
        /// Pull request URL, if one was opened or the remote printed one.
        pull_request_url: Option<String>,
        /// The base branch was protected, so a pull request was used.
        fell_back: bool,
        /// Files that were deliberately left out.
        excluded: Vec<Excluded>,
        /// Commit message used.
        message: String,
    },
}

/// Publish the collection at `root`: apply the `[git]` policy, commit, push
/// and open a pull request. `choice` answers an `ask` policy.
pub async fn publish_flow(
    root: PathBuf,
    env: PublishEnv,
    choice: Option<PublishMode>,
    message: Option<String>,
) -> Result<PublishReport, VcsError> {
    let r1 = root.clone();
    let (repo, plan, policy) = tokio::task::spawn_blocking(move || {
        let repo = Repo::open(&r1)?;
        let (policy, base) = policy_of(&r1);
        let plan = prepare(
            &repo,
            &PublishRequest {
                collection: Some(collection_dir(&repo, &r1)),
                message,
                base,
            },
        )?;
        Ok::<_, VcsError>((repo, plan, policy))
    })
    .await
    .map_err(join_err)??;

    let remote = plan.remote_url.as_deref().and_then(parse_remote);
    let mut protected = false;
    if let (Some(tok), Some((_, owner, name))) = (&env.token, &remote) {
        // Unknown protection is treated as unprotected: a rejected push still falls back.
        protected = base_protected(tok, &env.api_url, owner, name, &plan.base)
            .await
            .unwrap_or(false);
    }
    let mode = match (decide(policy, protected), choice) {
        (Decision::Direct, _) => PublishMode::Direct,
        (Decision::Pr { .. }, _) => PublishMode::Pr,
        (Decision::Ask, Some(m)) => m,
        (Decision::Ask, None) => {
            return Ok(PublishReport::NeedsChoice {
                message: plan.message,
            });
        }
    };
    let fell_back_early = protected && policy != PublishPolicy::Pr;
    let user = git_user(&repo);
    let plan2 = plan.clone();
    let outcome = tokio::task::spawn_blocking(move || execute(&repo, &plan2, mode, &user))
        .await
        .map_err(join_err)??;

    let mut url = outcome.pull_request_url.clone();
    if outcome.mode == PublishMode::Pr
        && let (Some(tok), Some((_, owner, name))) = (&env.token, &remote)
    {
        let pr = open_pull_request(
            tok,
            &env.api_url,
            &NewPullRequest {
                owner,
                repo: name,
                head: &outcome.branch,
                base: &plan.base,
                title: &plan.message,
                summary: &plan.summary,
            },
        )
        .await;
        match pr {
            Ok(pr) => url = Some(pr.html_url),
            // The branch is already pushed; the remote's own URL still works.
            Err(e) if url.is_none() => return Err(e),
            Err(_) => {}
        }
    }
    Ok(PublishReport::Done {
        mode: outcome.mode,
        branch: outcome.branch,
        pull_request_url: url,
        fell_back: outcome.fell_back || fell_back_early,
        excluded: plan.excluded,
        message: plan.message,
    })
}

fn join_err(e: tokio::task::JoinError) -> VcsError {
    VcsError::Invalid {
        what: "task",
        reason: e.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rigel_model::fs::{save_collection_meta, save_request};
    use rigel_model::{CollectionMeta, GitSettings, Request};
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        assert!(ok, "git {args:?}");
    }

    fn have_git() -> bool {
        tool_present(Command::new("git").arg("--version").output().is_ok(), "git")
    }

    /// Whether `tool` can run (`found`). A missing tool fails the test when `RIGEL_REQUIRE_TOOLS`
    /// names it (CI lists the tools its runners have); otherwise it prints a skip note that
    /// `cargo test` shows, so a missing tool is never a silent pass (RIGEL-AUDIT-056).
    pub(crate) fn tool_present(found: bool, tool: &str) -> bool {
        if found {
            return true;
        }
        let required = std::env::var("RIGEL_REQUIRE_TOOLS").unwrap_or_default();
        assert!(
            !required.split([' ', ',']).any(|t| t == tool),
            "{tool} is not installed, but RIGEL_REQUIRE_TOOLS lists it"
        );
        // Straight to the stderr handle: libtest hides `eprintln!` output of passing tests.
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED, not run: {tool} is not installed"
        );
        false
    }

    fn meta(policy: PublishPolicy) -> CollectionMeta {
        CollectionMeta {
            network: Default::default(),
            name: "C".into(),
            format: 1,
            description: None,
            auth: rigel_model::Auth::None,
            scripts: Default::default(),
            git: GitSettings {
                publish: policy,
                base: None,
            },
        }
    }

    /// A work repo with origin, collection at `<repo>/api`.
    fn setup(policy: PublishPolicy) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("o.git");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--bare", "--initial-branch=main"]);
        let work = tmp.path().join("w");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "--initial-branch=main"]);
        git(&work, &["config", "user.name", "Dev One"]);
        git(&work, &["config", "user.email", "d@example.com"]);
        git(&work, &["config", "commit.gpgsign", "false"]);
        // The repository root is the project, the collection below it (ADR 0030).
        crate::test_project::make(&work);
        let api = work.join("api");
        save_collection_meta(&api, &meta(policy)).unwrap();
        save_request(&api.join("a.req.toml"), &Request::new("A", "GET", "/a")).unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-m", "seed"]);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&work, &["push", "-u", "origin", "main"]);
        (tmp, work, api)
    }

    #[test]
    fn diff_lines_flatten_in_order() {
        use rigel_vcs::{CollectionChanges, Modified, RequestRef};
        let rr = |m: &str, n: &str| RequestRef {
            path: format!("{n}.req.toml"),
            name: n.into(),
            method: m.into(),
        };
        let s = ChangeSummary {
            collections: vec![CollectionChanges {
                collection: "api".into(),
                added: vec![rr("POST", "Create")],
                modified: vec![Modified {
                    request: rr("GET", "List"),
                    fields: vec!["url", "headers"],
                }],
                removed: vec![rr("DELETE", "Old")],
                settings_changed: true,
                ..Default::default()
            }],
            warnings: vec![],
        };
        let l = diff_lines(&s);
        let shown: Vec<String> = l.iter().map(|d| format!("{} {}", d.sign, d.text)).collect();
        assert_eq!(
            shown,
            [
                "+ POST Create",
                "~ GET List (url, headers)",
                "- DELETE Old",
                "~ folder settings"
            ]
        );
    }

    #[test]
    fn snapshot_reports_changes_and_policy() {
        if !have_git() {
            return;
        }
        let (_t, _work, api) = setup(PublishPolicy::Pr);
        save_request(&api.join("b.req.toml"), &Request::new("B", "POST", "/b")).unwrap();
        std::fs::write(api.join(".env"), "X=1").unwrap();
        let s = load_snapshot(&api);
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!(s.policy, PublishPolicy::Pr);
        assert_eq!(s.file_count, 1);
        assert_eq!(s.suggested_message, "Add POST B");
        assert_eq!(s.changes[0].sign, '+');
        assert_eq!(s.excluded.len(), 1);
        assert_eq!(s.branches, ["main"]);
    }

    #[test]
    fn snapshot_of_a_plain_folder() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_snapshot(tmp.path()).not_a_repo);
    }

    #[test]
    fn publish_pr_policy_pushes_a_branch_without_a_token() {
        if !have_git() {
            return;
        }
        let (_t, work, api) = setup(PublishPolicy::Pr);
        save_request(&api.join("b.req.toml"), &Request::new("B", "POST", "/b")).unwrap();
        let env = PublishEnv {
            token: None,
            api_url: String::new(),
        };
        let rep = crate::exec::runtime()
            .block_on(publish_flow(api.clone(), env, None, None))
            .unwrap();
        let PublishReport::Done { mode, branch, .. } = rep else {
            panic!("expected Done");
        };
        assert_eq!(mode, PublishMode::Pr);
        assert!(branch.starts_with("rigel/dev-one/add-post-b"), "{branch}");
        let snap = load_snapshot(&work.join("api"));
        assert_eq!(snap.branch.as_deref(), Some(branch.as_str()));
    }

    #[test]
    fn ask_policy_needs_a_choice_then_publishes() {
        if !have_git() {
            return;
        }
        let (_t, _work, api) = setup(PublishPolicy::Ask);
        save_request(&api.join("b.req.toml"), &Request::new("B", "POST", "/b")).unwrap();
        let env = PublishEnv {
            token: None,
            api_url: String::new(),
        };
        let rt = crate::exec::runtime();
        let first = rt
            .block_on(publish_flow(api.clone(), env.clone(), None, None))
            .unwrap();
        assert!(matches!(first, PublishReport::NeedsChoice { .. }));
        let second = rt
            .block_on(publish_flow(
                api.clone(),
                env,
                Some(PublishMode::Direct),
                Some("Custom message".into()),
            ))
            .unwrap();
        assert!(matches!(
            second,
            PublishReport::Done {
                mode: PublishMode::Direct,
                ..
            }
        ));
    }

    #[test]
    fn commit_and_branch_helpers() {
        if !have_git() {
            return;
        }
        let (_t, work, api) = setup(PublishPolicy::Ask);
        save_request(&api.join("c.req.toml"), &Request::new("C", "GET", "/c")).unwrap();
        commit(&api, "").unwrap();
        switch_branch(&api, "topic", true).unwrap();
        assert_eq!(load_snapshot(&api).branches, ["topic", "main"]);
        switch_branch(&api, "main", false).unwrap();
        assert_eq!(load_snapshot(&work).branch.as_deref(), Some("main"));
        assert_eq!(load_snapshot(&api).ahead, 1);
        assert!(push(&api).is_ok());
        assert_eq!(load_snapshot(&api).ahead, 0);
    }
}
