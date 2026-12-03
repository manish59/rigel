//! Version-control window logic: no gpui, so it is unit-testable with temp
//! repos and a fake GitHub. Everything blocking is meant for the blocking pool;
//! the pull request functions are async and run on `exec::runtime()`.

use std::path::Path;

use rigel_vcs::github::Token;
use rigel_vcs::provider::{
    AnyProvider, CheckState, Credential, NewComment, NewPr, PrFilter, Provider, ProviderKind,
    PullRequestInfo, RepoRef, ReviewEvent,
};
use rigel_vcs::review::{self, PrReview};
use rigel_vcs::{
    Conflict, DiffSource, FileDiff, Hunk, MergeOutcome, Repo, Resolution, ResolveOutcome,
    WorkChange,
};

/// Env var that points the pull request client at another GitHub API (GitHub Enterprise, tests).
pub const API_ENV: &str = "RIGEL_GITHUB_API_URL";

fn e2s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// What the window shows about the repository.
#[derive(Debug, Clone, Default)]
pub struct Overview {
    /// Current branch.
    pub branch: Option<String>,
    /// Local branches.
    pub branches: Vec<String>,
    /// A merge is waiting to be completed or aborted.
    pub merge_in_progress: bool,
    /// Open merge conflicts.
    pub conflicts: Vec<Conflict>,
    /// Changed files with their staged state.
    pub work: Vec<WorkChange>,
    /// The branch has an upstream (pull-merge works).
    pub has_upstream: bool,
    /// The folder is not inside a git repository.
    pub not_a_repo: bool,
    /// The repository's pull requests page on GitHub, when `origin` is on GitHub.
    pub pulls_url: Option<String>,
}

/// `https://<host>/<owner>/<repo>/pulls` for a GitHub `origin` URL (https or ssh).
pub fn github_pulls_url(origin: &str) -> Option<String> {
    let (host, owner, repo) = rigel_vcs::publish::parse_remote(origin)?;
    let host = host.to_ascii_lowercase();
    (host == "github.com" || host.starts_with("github."))
        .then(|| format!("https://{host}/{owner}/{repo}/pulls"))
}

/// Load the repository state for the collection at `root`.
pub fn load_overview(root: &Path) -> Overview {
    let Ok(repo) = Repo::open(root) else {
        return Overview {
            not_a_repo: true,
            ..Overview::default()
        };
    };
    let merging = repo.merge_in_progress();
    Overview {
        branch: repo.current_branch(),
        branches: rigel_vcs::publish::local_branches(&repo).unwrap_or_default(),
        merge_in_progress: merging,
        conflicts: if merging {
            repo.conflicts().unwrap_or_default()
        } else {
            Vec::new()
        },
        work: repo.work_changes().unwrap_or_default(),
        has_upstream: repo.status().is_ok_and(|s| s.upstream.is_some()),
        not_a_repo: false,
        pulls_url: repo.remote_url().as_deref().and_then(github_pulls_url),
    }
}

fn repo_of(root: &Path) -> Result<Repo, String> {
    Repo::open(root).map_err(e2s)
}

/// Semantic and raw diffs for `src`.
pub fn load_diffs(root: &Path, src: &DiffSource) -> Result<Vec<FileDiff>, String> {
    repo_of(root)?.file_diffs(src).map_err(e2s)
}

/// Stage (`on`) or unstage whole files.
pub fn set_staged(root: &Path, paths: &[String], on: bool) -> Result<(), String> {
    let repo = repo_of(root)?;
    if on {
        repo.stage_paths(paths)
    } else {
        repo.unstage_paths(paths)
    }
    .map_err(e2s)
}

/// Hunks of one file, unstaged or staged.
pub fn file_hunks(root: &Path, path: &str, staged: bool) -> Result<Vec<Hunk>, String> {
    repo_of(root)?.hunks(path, staged).map_err(e2s)
}

/// Stage (`staged = false`) or unstage (`staged = true`) one hunk.
pub fn apply_hunk(root: &Path, path: &str, index: usize, staged: bool) -> Result<(), String> {
    repo_of(root)?.apply_hunk(path, index, staged).map_err(e2s)
}

/// Commit what is staged.
pub fn commit_staged(root: &Path, message: &str) -> Result<String, String> {
    repo_of(root)?.commit_staged(message).map_err(e2s)
}

/// True when `err` means git needs the commit author's name and email.
pub fn is_identity_error(err: &str) -> bool {
    rigel_vcs::is_identity_error(err)
}

/// Save the commit author for this repository (or for every repository when `global`).
pub fn set_identity(root: &Path, name: &str, email: &str, global: bool) -> Result<(), String> {
    repo_of(root)?
        .set_identity(name, email, global)
        .map_err(e2s)
}

/// Merge `branch` (or the upstream when `None`) into the current branch.
pub fn merge(root: &Path, branch: Option<&str>) -> Result<MergeOutcome, String> {
    let repo = repo_of(root)?;
    match branch {
        Some(b) => repo.merge(b),
        None => repo.pull_merge(),
    }
    .map_err(e2s)
}

/// Settle one conflicting field (empty `field`: the whole file).
pub fn resolve(
    root: &Path,
    file: &str,
    field: &str,
    how: Resolution,
) -> Result<ResolveOutcome, String> {
    repo_of(root)?
        .resolve_conflict(file, field, how)
        .map_err(e2s)
}

/// Commit the finished merge.
pub fn merge_continue(root: &Path) -> Result<String, String> {
    repo_of(root)?.merge_continue().map_err(e2s)
}

/// Abandon the merge.
pub fn merge_abort(root: &Path) -> Result<(), String> {
    repo_of(root)?.merge_abort().map_err(e2s)
}

/// Text of a working-tree file, for the raw editor.
pub fn read_file(root: &Path, rel: &str) -> String {
    let Ok(repo) = Repo::open(root) else {
        return String::new();
    };
    std::fs::read_to_string(repo.root().join(rel)).unwrap_or_default()
}

// ---- pull requests ----------------------------------------------------------

/// A GitHub client for the repository at `root`.
pub struct Remote {
    /// The API client.
    pub provider: AnyProvider,
    /// The repository on the host.
    pub repo: RepoRef,
}

/// Build a client from the `origin` URL, an API base and a token.
pub fn remote_with(root: &Path, api: &str, token: Token) -> Result<Remote, String> {
    let repo = repo_of(root)?;
    let url = repo
        .remote_url()
        .ok_or("This repository has no `origin` remote")?;
    let r = RepoRef::from_remote(ProviderKind::GitHub, &url)
        .ok_or_else(|| format!("Cannot read a GitHub repository from {url}"))?;
    let provider = AnyProvider::new(ProviderKind::GitHub, Some(api), Credential::Bearer(token))
        .map_err(e2s)?;
    Ok(Remote { provider, repo: r })
}

/// A client using the keychain token (or `GITHUB_TOKEN`, `gh auth token`).
pub fn remote(root: &Path) -> Result<Remote, String> {
    let store = crate::panels::github::token_store::app_token_store();
    let token = rigel_vcs::github_auth::resolve_token_with_store(store.as_ref())
        .ok_or("Sign in to GitHub first (command palette: GitHub: sign in)")?;
    let api = std::env::var(API_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| rigel_vcs::github::DEFAULT_API_URL.to_owned());
    remote_with(root, &api, token)
}

/// Pull requests of the repository.
pub async fn list_prs(r: &Remote, filter: PrFilter) -> Result<Vec<PullRequestInfo>, String> {
    r.provider.list_prs(&r.repo, filter).await.map_err(e2s)
}

/// Everything the review screen shows.
#[derive(Debug, Clone)]
pub struct ReviewData {
    /// The pull request, comments, checks.
    pub review: PrReview,
    /// Field-level diffs of the changed files.
    pub diffs: Vec<FileDiff>,
}

/// Fetch a pull request with its comments, checks and semantic diff.
pub async fn load_review(root: &Path, r: &Remote, number: u64) -> Result<ReviewData, String> {
    let (pr, comments, checks) = futures_util::future::join3(
        r.provider.get_pr(&r.repo, number),
        r.provider.pr_comments(&r.repo, number),
        r.provider.pr_checks(&r.repo, number),
    )
    .await;
    let pr = pr.map_err(e2s)?;
    let mut warnings = Vec::new();
    let comments = comments.unwrap_or_else(|e| {
        warnings.push(format!("comments: {e}"));
        Vec::new()
    });
    let checks = checks.unwrap_or_else(|e| {
        warnings.push(format!("checks: {e}"));
        Vec::new()
    });
    let head_ref = r.provider.pr_head_ref(number);
    let (root2, pr2) = (root.to_owned(), pr.clone());
    let local = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let repo = repo_of(&root2)?;
        let local = review::local_changes(&repo, &pr2, head_ref.as_deref()).map_err(e2s)?;
        let n = pr2.number;
        let (base, head) = (
            format!("refs/rigel/pr/{n}/base"),
            format!("refs/rigel/pr/{n}/head"),
        );
        let mb = repo.merge_base(&base, &head).map_err(e2s)?;
        let diffs = repo
            .file_diffs(&DiffSource::Revs { old: mb, new: head })
            .map_err(e2s)?;
        Ok((local, diffs))
    })
    .await
    .map_err(e2s)?;
    let (local, diffs) = match local {
        Ok((l, d)) => (Some(l), d),
        Err(e) => {
            warnings.push(format!("diff: {e}"));
            (None, Vec::new())
        }
    };
    let review = review::assemble(pr, comments, checks, local, warnings);
    Ok(ReviewData { review, diffs })
}

/// Submit a review verdict.
pub async fn submit_review(
    r: &Remote,
    number: u64,
    event: ReviewEvent,
    body: &str,
) -> Result<(), String> {
    r.provider
        .submit_review(&r.repo, number, event, body)
        .await
        .map_err(e2s)
}

/// Post a comment (on a file line when set).
pub async fn add_comment(r: &Remote, number: u64, c: NewComment) -> Result<(), String> {
    r.provider
        .add_comment(&r.repo, number, &c)
        .await
        .map(|_| ())
        .map_err(e2s)
}

/// Push the current branch and open a pull request from it.
pub async fn create_pr(
    root: &Path,
    r: &Remote,
    title: String,
    body: String,
    draft: bool,
) -> Result<PullRequestInfo, String> {
    let root2 = root.to_owned();
    let head = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let repo = repo_of(&root2)?;
        let head = repo
            .current_branch()
            .ok_or("HEAD is detached; switch to a branch first")?;
        repo.push(true).map_err(e2s)?;
        Ok(head)
    })
    .await
    .map_err(e2s)??;
    let base = r.provider.default_branch(&r.repo).await.map_err(e2s)?;
    if head == base {
        return Err(format!(
            "You are on the base branch ({base}). Switch to a feature branch first."
        ));
    }
    if title.trim().is_empty() {
        return Err("Enter a title".into());
    }
    r.provider
        .create_pr(
            &r.repo,
            &NewPr {
                title,
                body,
                head,
                base,
                draft,
            },
        )
        .await
        .map_err(e2s)
}

/// Switch to a local branch holding the pull request's head.
pub fn checkout_pr(root: &Path, number: u64) -> Result<String, String> {
    repo_of(root)?
        .checkout_pr(number, &format!("refs/pull/{number}/head"))
        .map_err(e2s)
}

/// Label for a check state.
pub fn check_label(s: CheckState) -> &'static str {
    match s {
        CheckState::Pending => "running",
        CheckState::Success => "passing",
        CheckState::Failure => "failing",
        CheckState::Neutral => "no checks",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    #[test]
    fn github_origins_link_to_their_pull_requests() {
        assert_eq!(
            github_pulls_url("https://github.com/acme/api.git").as_deref(),
            Some("https://github.com/acme/api/pulls")
        );
        assert_eq!(
            github_pulls_url("git@github.com:acme/api.git").as_deref(),
            Some("https://github.com/acme/api/pulls")
        );
        assert_eq!(github_pulls_url("https://gitlab.com/acme/api.git"), None);
        assert_eq!(github_pulls_url("not a url"), None);
    }

    /// A tiny fake GitHub: answers `(method, path)` with canned JSON and records requests.
    fn fake_github(
        routes: Vec<(&'static str, &'static str, u16, String)>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut sock in l.incoming().flatten() {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, want) = loop {
                    let n = sock.read(&mut chunk).unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len = text[..i]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        break (i + 4, len);
                    }
                    if n == 0 {
                        break (buf.len(), 0);
                    }
                };
                while buf.len() < head_end + want {
                    let n = sock.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                let line = text.lines().next().unwrap_or("").to_owned();
                let mut it = line.split_whitespace();
                let (m, p) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
                let p = p.split('?').next().unwrap_or("");
                log.lock()
                    .unwrap()
                    .push(format!("{m} {p} {}", &text[head_end.min(text.len())..]));
                let (code, body) = routes
                    .iter()
                    .find(|(rm, rp, ..)| *rm == m && *rp == p)
                    .map_or((404, "{}".to_owned()), |(_, _, c, b)| (*c, b.clone()));
                let resp = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes());
            }
        });
        (url, seen)
    }

    /// git without the user's global or system config (as on a CI runner); `init` also
    /// writes a repo-local identity, which the code under test needs to commit and merge.
    fn git(dir: &Path, args: &[&str]) {
        let run = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .status()
                .is_ok_and(|s| s.success())
        };
        assert!(run(args), "git {args:?}");
        if args.first() == Some(&"init") {
            assert!(run(&["config", "user.name", "t"]));
            assert!(run(&["config", "user.email", "t@t"]));
        }
    }

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(d.path().join("rigel.toml"), "name = \"c\"\n").unwrap();
        std::fs::write(
            d.path().join("a.req.toml"),
            "name = \"A\"\nmethod = \"GET\"\nurl = \"http://x\"\n",
        )
        .unwrap();
        git(d.path(), &["add", "."]);
        git(d.path(), &["commit", "-q", "-m", "init"]);
        git(
            d.path(),
            &["remote", "add", "origin", "https://github.com/acme/api.git"],
        );
        d
    }

    fn pr_json(n: u64) -> serde_json::Value {
        json!({"number": n, "title": "Tweak A", "state": "open", "merged_at": null,
               "user": {"login": "ann"}, "head": {"ref": "feat", "sha": "abc"},
               "base": {"ref": "main"}, "html_url": "https://gh/pr", "body": "", "draft": false})
    }

    #[test]
    fn lists_prs_reviews_and_comments_against_a_fake_github() {
        let d = repo();
        let ok = |v: serde_json::Value| v.to_string();
        let (url, seen) = fake_github(vec![
            ("GET", "/repos/acme/api/pulls", 200, ok(json!([pr_json(7)]))),
            (
                "POST",
                "/repos/acme/api/pulls/7/reviews",
                200,
                ok(json!({"id": 1})),
            ),
            (
                "POST",
                "/repos/acme/api/issues/7/comments",
                201,
                ok(json!({"id": 2, "user": {"login": "me"}, "body": "ok", "created_at": "t"})),
            ),
        ]);
        let r = remote_with(d.path(), &url, Token::new("tok")).unwrap();
        crate::exec::runtime().block_on(async {
            let prs = list_prs(&r, PrFilter::Open).await.unwrap();
            assert_eq!((prs[0].number, prs[0].author.as_str()), (7, "ann"));
            submit_review(&r, 7, ReviewEvent::Approve, "")
                .await
                .unwrap();
            add_comment(
                &r,
                7,
                NewComment {
                    body: "ok".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let err = submit_review(&r, 7, ReviewEvent::RequestChanges, "")
                .await
                .unwrap_err();
            assert!(
                err.contains("needs a comment") && !err.contains("tok"),
                "{err}"
            );
        });
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(
            |l| l.starts_with("POST /repos/acme/api/pulls/7/reviews") && l.contains("APPROVE")
        ));
        // The rejected request never reached the server.
        assert_eq!(seen.iter().filter(|l| l.contains("/reviews")).count(), 1);
    }

    #[test]
    fn remote_requires_a_github_origin() {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q"]);
        assert!(remote_with(d.path(), "http://x", Token::new("t")).is_err());
    }

    #[test]
    fn overview_stage_commit_and_merge_conflict_round_trip() {
        let d = repo();
        let root = d.path();
        assert!(load_overview(root).work.is_empty());
        std::fs::write(
            root.join("a.req.toml"),
            "name = \"A\"\nmethod = \"POST\"\nurl = \"http://x\"\n",
        )
        .unwrap();
        let ov = load_overview(root);
        assert_eq!(ov.work.len(), 1);
        set_staged(root, &["a.req.toml".into()], true).unwrap();
        commit_staged(root, "post").unwrap();
        // A branch that edits the same field differently, and the same file's other field.
        git(root, &["switch", "-q", "-c", "other", "HEAD~1"]);
        std::fs::write(
            root.join("a.req.toml"),
            "name = \"A\"\nmethod = \"PUT\"\nurl = \"http://y\"\n",
        )
        .unwrap();
        git(root, &["commit", "-q", "-am", "put"]);
        git(root, &["switch", "-q", "main"]);
        let MergeOutcome::Conflicted { conflicts, .. } = merge(root, Some("other")).unwrap() else {
            panic!("expected a conflict");
        };
        // method conflicts; url (only theirs changed) merges on its own.
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].field, "method");
        let ov = load_overview(root);
        assert!(ov.merge_in_progress && ov.conflicts.len() == 1);
        assert!(merge_continue(root).is_err());
        let out = resolve(root, "a.req.toml", "method", Resolution::Theirs).unwrap();
        assert!(out.merge_ready);
        merge_continue(root).unwrap();
        let text = std::fs::read_to_string(root.join("a.req.toml")).unwrap();
        assert!(text.contains("PUT") && text.contains("http://y"), "{text}");
        assert!(!load_overview(root).merge_in_progress);
    }

    #[test]
    fn abort_restores_the_previous_state() {
        let d = repo();
        let root = d.path();
        git(root, &["switch", "-q", "-c", "other"]);
        std::fs::write(root.join("a.req.toml"), "name = \"A\"\nmethod = \"PUT\"\n").unwrap();
        git(root, &["commit", "-q", "-am", "put"]);
        git(root, &["switch", "-q", "main"]);
        std::fs::write(root.join("a.req.toml"), "name = \"A\"\nmethod = \"POST\"\n").unwrap();
        git(root, &["commit", "-q", "-am", "post"]);
        assert!(matches!(
            merge(root, Some("other")).unwrap(),
            MergeOutcome::Conflicted { .. }
        ));
        merge_abort(root).unwrap();
        assert!(!load_overview(root).merge_in_progress);
        assert!(read_file(root, "a.req.toml").contains("POST"));
    }
}
