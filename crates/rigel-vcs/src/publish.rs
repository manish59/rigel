//! Publish: share local collection edits through the remote.
//!
//! Cmd+S only saves files; publishing is a separate step with a per-collection
//! policy (`[git] publish` in `rigel.toml`): `direct` commits and pushes to the
//! base branch, `pr` pushes a `rigel/<user>/<summary>` branch and opens a pull
//! request, `ask` leaves the choice to the caller. A protected base branch
//! always falls back to `pr`.
//!
//! The flow is split so UIs can show each step: [`prepare`] (blocking),
//! [`base_protected`] (async GitHub), [`decide`], [`execute`] (blocking),
//! [`open_pull_request`] (async GitHub).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rigel_model::PublishPolicy;
use serde::Deserialize;

use crate::diff::{ChangeSummary, CollectionChanges, Modified, diff_trees};
use crate::git::{ChangeKind, Repo, redact};
use crate::github::Token;
use crate::{Result, VcsError};

/// SHA of the empty tree, the "before" of a repository with no commits.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// Longest commit subject line.
const SUBJECT_MAX: usize = 72;

/// How a publish will land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishMode {
    /// Commit and push to the base branch.
    Direct,
    /// Push a new branch and open a pull request.
    Pr,
}

/// What [`decide`] concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Publish directly to the base branch.
    Direct,
    /// Publish through a pull request; `fallback` is true when the base branch
    /// is protected although the policy did not ask for a pull request.
    Pr {
        /// The policy was overridden because the base is protected.
        fallback: bool,
    },
    /// The policy is `ask`: the caller must prompt.
    Ask,
}

/// Pick the publish mode from the policy and whether the base is protected.
pub fn decide(policy: PublishPolicy, base_protected: bool) -> Decision {
    match (policy, base_protected) {
        (PublishPolicy::Pr, _) => Decision::Pr { fallback: false },
        (_, true) => Decision::Pr { fallback: true },
        (PublishPolicy::Direct, false) => Decision::Direct,
        (PublishPolicy::Ask, false) => Decision::Ask,
    }
}

/// A file that will not be published, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excluded {
    /// Repo-relative path.
    pub path: String,
    /// Human-readable reason.
    pub reason: String,
}

/// Inputs for [`prepare`].
#[derive(Debug, Clone, Default)]
pub struct PublishRequest {
    /// Only publish this collection (repo-relative dir, `.` for the root).
    pub collection: Option<String>,
    /// Commit message; generated from the request diff when `None`.
    pub message: Option<String>,
    /// Base branch override (`[git] base`); defaults to the repo's default branch.
    pub base: Option<String>,
}

/// Everything known before anything is committed.
#[derive(Debug, Clone)]
pub struct PublishPlan {
    /// Files that will be committed.
    pub files: Vec<PathBuf>,
    /// Files skipped (drafts, secrets).
    pub excluded: Vec<Excluded>,
    /// Request-level diff of what will be published.
    pub summary: ChangeSummary,
    /// Commit message (generated unless one was given).
    pub message: String,
    /// Base branch.
    pub base: String,
    /// URL of `origin`, if any (credentials redacted).
    pub remote_url: Option<String>,
}

/// Result of [`execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishOutcome {
    /// Mode actually used (may differ from the requested one after a rejected push).
    pub mode: PublishMode,
    /// Branch pushed.
    pub branch: String,
    /// New commit id.
    pub commit: String,
    /// A direct push was rejected by branch protection and became a pull request.
    pub fell_back: bool,
    /// "Open a pull request" URL printed by the remote, if any.
    pub pull_request_url: Option<String>,
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

fn describe(method: &str, name: &str) -> String {
    format!("{method} {name}")
}

fn join_and(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [a] => (*a).to_owned(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn modified_phrase(m: &Modified) -> String {
    let what = describe(&m.request.method, &m.request.name);
    let fields: Vec<&str> = m
        .fields
        .iter()
        .map(|f| if *f == "url" { "URL" } else { *f })
        .collect();
    if fields.is_empty() || fields.len() > 3 {
        format!("update {what}")
    } else {
        format!("update {what} {}", join_and(&fields))
    }
}

/// Every change in a summary as a short phrase, e.g. `add POST Create user`.
fn phrases(summary: &ChangeSummary) -> Vec<String> {
    let mut out = Vec::new();
    for c in &summary.collections {
        out.extend(
            c.added
                .iter()
                .map(|r| format!("add {}", describe(&r.method, &r.name))),
        );
        out.extend(c.modified.iter().map(modified_phrase));
        out.extend(
            c.removed
                .iter()
                .map(|r| format!("remove {}", describe(&r.method, &r.name))),
        );
        out.extend(c.renamed.iter().map(|r| {
            format!(
                "move {} to {}",
                describe(&r.request.method, &r.request.name),
                r.to
            )
        }));
        if c.settings_changed {
            out.push(if c.collection == "." {
                "update collection settings".to_owned()
            } else {
                format!("update {} settings", c.collection)
            });
        }
    }
    out
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Generate a commit message from a request-level diff.
///
/// The subject joins the changes ("Add POST Create user; update GET List users
/// URL"). If that exceeds 72 characters the subject is a count and the full
/// list goes in the body.
pub fn commit_message(summary: &ChangeSummary) -> String {
    let ph = phrases(summary);
    if ph.is_empty() {
        return "Update collection".to_owned();
    }
    let joined = capitalize(&ph.join("; "));
    if joined.chars().count() <= SUBJECT_MAX {
        return joined;
    }
    let body: Vec<String> = ph.iter().map(|p| format!("- {}", capitalize(p))).collect();
    format!(
        "Update {} request change{}\n\n{}",
        ph.len(),
        if ph.len() == 1 { "" } else { "s" },
        body.join("\n")
    )
}

fn slug(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= max {
            break;
        }
    }
    out.trim_matches('-').to_owned()
}

/// Branch name `rigel/<user>/<summary>`; appends `-2`, `-3`, ... while `exists` says it is taken.
pub fn branch_name(user: &str, message: &str, exists: impl Fn(&str) -> bool) -> String {
    let user = match slug(user, 32) {
        u if u.is_empty() => "user".to_owned(),
        u => u,
    };
    let subject = message.lines().next().unwrap_or("");
    let summary = match slug(subject, 40) {
        s if s.is_empty() => "update".to_owned(),
        s => s,
    };
    let base = format!("rigel/{user}/{summary}");
    let mut name = base.clone();
    let mut n = 2;
    while exists(&name) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

/// Markdown body for a pull request: the request-level diff.
pub fn pr_body(summary: &ChangeSummary) -> String {
    fn section(out: &mut String, c: &CollectionChanges) {
        out.push_str(&format!("### {}\n\n", c.collection));
        for r in &c.added {
            out.push_str(&format!("- Added `{}` {}\n", r.method, r.name));
        }
        for m in &c.modified {
            out.push_str(&format!(
                "- Modified `{}` {} ({})\n",
                m.request.method,
                m.request.name,
                m.fields.join(", ")
            ));
        }
        for r in &c.removed {
            out.push_str(&format!("- Removed `{}` {}\n", r.method, r.name));
        }
        for r in &c.renamed {
            out.push_str(&format!(
                "- Moved `{}` {}: `{}` to `{}`\n",
                r.request.method, r.request.name, r.from, r.to
            ));
        }
        if c.settings_changed {
            out.push_str("- Collection settings, variables or environments changed\n");
        }
        out.push('\n');
    }
    let mut out = String::from("## Request changes\n\n");
    if summary.collections.is_empty() {
        out.push_str("No request-level changes.\n\n");
    }
    for c in &summary.collections {
        section(&mut out, c);
    }
    out.push_str("Published from Rigel.\n");
    out
}

/// Why a file must never be published, judged by its path alone.
pub fn excluded_reason(path: &str) -> Option<&'static str> {
    let p = Path::new(path);
    let in_dir = p.components().any(|c| {
        c.as_os_str().to_str().is_some_and(|s| {
            [".rigel", "drafts", ".drafts"]
                .iter()
                .any(|n| s.eq_ignore_ascii_case(n))
        })
    });
    if in_dir {
        return Some("unsaved draft or local state");
    }
    let name = p.file_name()?.to_str()?.to_ascii_lowercase();
    if name.starts_with(".env") || name.ends_with(".local.toml") || name.contains("secret") {
        return Some("local secrets file");
    }
    if [".pem", ".key", ".p12", ".pfx", ".jks"]
        .iter()
        .any(|e| name.ends_with(e))
    {
        return Some("private key or certificate");
    }
    None
}

/// Split `https://host/owner/repo(.git)` or `git@host:owner/repo.git` into `(host, owner, repo)`.
pub fn parse_remote(url: &str) -> Option<(String, String, String)> {
    let rest = if let Some((_, r)) = url.split_once("://") {
        r.split_once('@').map_or(r, |(_, h)| h).to_owned()
    } else {
        let (_, r) = url.split_once('@')?;
        r.replacen(':', "/", 1)
    };
    let mut it = rest.trim_end_matches('/').split('/');
    let host = it.next()?.split(':').next()?.to_owned();
    let owner = it.next()?.to_owned();
    let repo = it.next()?.trim_end_matches(".git").to_owned();
    (it.next().is_none() && !host.is_empty() && !owner.is_empty() && !repo.is_empty())
        .then_some((host, owner, repo))
}

// ---------------------------------------------------------------------------
// Plumbing (blocking)
// ---------------------------------------------------------------------------

fn cmd(root: &Path) -> Command {
    let mut c = Command::new("git");
    c.args(["-c", "core.quotepath=off", "-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(root)
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    c
}

fn run(mut c: Command, what: &str) -> Result<String> {
    let out = c.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            VcsError::GitMissing
        } else {
            VcsError::Io {
                path: PathBuf::from("git"),
                source: e,
            }
        }
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if crate::is_identity_error(&stderr) {
            return Err(VcsError::IdentityUnknown);
        }
        return Err(VcsError::Git {
            command: what.to_owned(),
            stderr: redact(stderr.trim()),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn text(root: &Path, args: &[&str]) -> Result<String> {
    let mut c = cmd(root);
    c.args(args);
    run(c, args.first().copied().unwrap_or("git"))
}

fn branch_exists(root: &Path, name: &str) -> bool {
    text(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ],
    )
    .is_ok()
}

/// Tree id of HEAD plus the working-tree changes to `paths`, built in a
/// throwaway index so the real index and working tree are untouched.
fn tree_with_changes(root: &Path, paths: &[PathBuf]) -> Result<String> {
    let index = text(root, &["rev-parse", "--git-path", "index"])?;
    let index = if Path::new(&index).is_absolute() {
        PathBuf::from(index)
    } else {
        root.join(index)
    };
    let tmp = tempfile::tempdir().map_err(|e| VcsError::Io {
        path: PathBuf::from("tempdir"),
        source: e,
    })?;
    let tmp_index = tmp.path().join("index");
    if index.is_file() {
        std::fs::copy(&index, &tmp_index).map_err(|e| VcsError::Io {
            path: index.clone(),
            source: e,
        })?;
    }
    let mut add = cmd(root);
    add.env("GIT_INDEX_FILE", &tmp_index)
        .args(["add", "-A", "--"])
        .args(paths);
    run(add, "add")?;
    let mut wt = cmd(root);
    wt.env("GIT_INDEX_FILE", &tmp_index).arg("write-tree");
    run(wt, "write-tree")
}

/// Local branch names, current branch first when `current` is known.
pub fn local_branches(repo: &Repo) -> Result<Vec<String>> {
    let out = text(
        repo.root(),
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )?;
    let mut names: Vec<String> = out.lines().map(str::to_owned).collect();
    names.sort();
    if let Some(cur) = repo.current_branch()
        && let Some(i) = names.iter().position(|n| *n == cur)
    {
        let c = names.remove(i);
        names.insert(0, c);
    }
    Ok(names)
}

/// The user's name for branch naming: `git config user.name`, then `$USER`, then `user`.
pub fn git_user(repo: &Repo) -> String {
    text(repo.root(), &["config", "user.name"])
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "user".to_owned())
}

/// Request-level diff of `paths` (working tree) against HEAD.
pub fn pending_summary(repo: &Repo, paths: &[PathBuf]) -> Result<ChangeSummary> {
    let tree = tree_with_changes(repo.root(), paths)?;
    let head = repo
        .resolve("HEAD")
        .unwrap_or_else(|_| EMPTY_TREE.to_owned());
    Ok(diff_trees(repo, &head, &tree))
}

/// Files in the collection at `collection_dir` that carry a secret variable's
/// value (such files must not be committed).
fn secret_leaks(root: &Path, collection_dir: &str) -> Vec<String> {
    let dir = root.join(collection_dir);
    let rel = |p: &str| {
        if collection_dir == "." {
            p.to_owned()
        } else {
            format!("{collection_dir}/{p}")
        }
    };
    let has_secret =
        |vars: &[rigel_model::Variable]| vars.iter().any(|v| v.secret && !v.value.is_empty());
    let mut leaks = Vec::new();
    if let Ok(c) = rigel_model::fs::load_collection(&dir)
        && has_secret(&c.meta.variables)
    {
        leaks.push(rel(rigel_model::fs::COLLECTION_FILE));
    }
    if let Ok(rd) = std::fs::read_dir(dir.join(rigel_model::fs::ENV_DIR)) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "toml")
                && let Ok(env) = rigel_model::fs::load_environment(&p)
                && has_secret(&env.variables)
                && let Some(n) = p.file_name().and_then(|n| n.to_str())
            {
                leaks.push(rel(&format!("{}/{n}", rigel_model::fs::ENV_DIR)));
            }
        }
    }
    leaks
}

fn default_base(repo: &Repo) -> String {
    text(
        repo.root(),
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .ok()
    .and_then(|s| s.strip_prefix("origin/").map(str::to_owned))
    .or_else(|| repo.current_branch())
    .unwrap_or_else(|| "main".to_owned())
}

/// Work out what would be published: files, exclusions, request diff, message.
pub fn prepare(repo: &Repo, req: &PublishRequest) -> Result<PublishPlan> {
    let status = repo.status()?;
    let mut files = Vec::new();
    let mut excluded = Vec::new();
    for cs in &status.collections {
        if req
            .collection
            .as_deref()
            .is_some_and(|c| c != cs.collection)
        {
            continue;
        }
        let leaks = secret_leaks(repo.root(), &cs.collection);
        for f in &cs.files {
            if f.kind == ChangeKind::Conflicted {
                return Err(VcsError::Invalid {
                    what: "publish",
                    reason: format!("{} has merge conflicts", f.path),
                });
            }
            if let Some(reason) = excluded_reason(&f.path) {
                excluded.push(Excluded {
                    path: f.path.clone(),
                    reason: reason.to_owned(),
                });
            } else if leaks.contains(&f.path) {
                excluded.push(Excluded {
                    path: f.path.clone(),
                    reason: "contains a secret variable value".to_owned(),
                });
            } else {
                files.push(PathBuf::from(&f.path));
            }
        }
    }
    if files.is_empty() {
        return Err(VcsError::NothingToCommit);
    }
    let summary = pending_summary(repo, &files)?;
    let message = match &req.message {
        Some(m) if !m.trim().is_empty() => m.clone(),
        _ => commit_message(&summary),
    };
    let base = req.base.clone().unwrap_or_else(|| default_base(repo));
    let remote_url = text(repo.root(), &["remote", "get-url", "origin"])
        .ok()
        .map(|u| redact(&u));
    Ok(PublishPlan {
        files,
        excluded,
        summary,
        message,
        base,
        remote_url,
    })
}

/// Commit the plan's files and push, per `mode` (blocking).
///
/// `Direct` requires the base branch to be checked out. If the remote rejects
/// the direct push because the branch is protected, the commit moves to a new
/// `rigel/<user>/...` branch, the base branch is restored and the result has
/// `fell_back` set. The caller then calls [`open_pull_request`].
pub fn execute(
    repo: &Repo,
    plan: &PublishPlan,
    mode: PublishMode,
    user: &str,
) -> Result<PublishOutcome> {
    let root = repo.root();
    let new_branch = || -> Result<String> {
        let name = branch_name(user, &plan.message, |n| branch_exists(root, n));
        repo.create_branch(&name)?;
        Ok(name)
    };
    match mode {
        PublishMode::Pr => {
            let branch = new_branch()?;
            let commit = repo.commit(&plan.message, Some(&plan.files))?;
            let pushed = repo.push(true)?;
            Ok(PublishOutcome {
                mode,
                branch,
                commit,
                fell_back: false,
                pull_request_url: pushed.pull_request_url,
            })
        }
        PublishMode::Direct => {
            let current = repo.current_branch();
            if current.as_deref() != Some(plan.base.as_str()) {
                return Err(VcsError::Invalid {
                    what: "publish",
                    reason: format!(
                        "direct publish needs the base branch `{}` checked out (on {})",
                        plan.base,
                        current.as_deref().unwrap_or("a detached HEAD")
                    ),
                });
            }
            let commit = repo.commit(&plan.message, Some(&plan.files))?;
            match repo.push(false) {
                Ok(p) => Ok(PublishOutcome {
                    mode,
                    branch: p.branch,
                    commit,
                    fell_back: false,
                    pull_request_url: p.pull_request_url,
                }),
                Err(VcsError::Git { stderr, .. }) if looks_protected(&stderr) => {
                    let branch = new_branch()?;
                    let pushed = repo.push(true)?;
                    // Put the base branch back where the remote has it.
                    let upstream = format!("origin/{}", plan.base);
                    text(root, &["branch", "-f", &plan.base, &upstream])?;
                    Ok(PublishOutcome {
                        mode: PublishMode::Pr,
                        branch,
                        commit,
                        fell_back: true,
                        pull_request_url: pushed.pull_request_url,
                    })
                }
                Err(e) => Err(e),
            }
        }
    }
}

fn looks_protected(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    s.contains("protected branch") || s.contains("gh006") || s.contains("pre-receive hook declined")
}

// ---------------------------------------------------------------------------
// GitHub (async)
// ---------------------------------------------------------------------------

/// A pull request that was opened.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PullRequest {
    /// Browser URL.
    pub html_url: String,
    /// Pull request number.
    pub number: u64,
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent("rigel")
        .build()
        .map_err(|e| VcsError::GitHub(e.to_string()))
}

fn api_err(e: reqwest::Error) -> VcsError {
    VcsError::GitHub(e.without_url().to_string())
}

fn segment(what: &'static str, s: &str) -> Result<()> {
    if s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(VcsError::Invalid {
            what,
            reason: format!("{s:?}"),
        });
    }
    Ok(())
}

/// Ask GitHub whether `branch` of `owner/repo` is protected.
pub async fn base_protected(
    token: &Token,
    api_url: &str,
    owner: &str,
    repo: &str,
    branch: &str,
) -> Result<bool> {
    segment("owner", owner)?;
    segment("repository", repo)?;
    if branch.is_empty() || branch.starts_with('-') || branch.contains(['?', '#', ' ']) {
        return Err(VcsError::Invalid {
            what: "branch",
            reason: format!("{branch:?}"),
        });
    }
    let url = format!(
        "{}/repos/{owner}/{repo}/branches/{branch}",
        api_url.trim_end_matches('/')
    );
    let resp = client()?
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .bearer_auth(token.expose())
        .send()
        .await
        .map_err(api_err)?;
    let status = resp.status();
    let body = resp.text().await.map_err(api_err)?;
    if !status.is_success() {
        let snippet: String = body.chars().take(200).collect();
        return Err(VcsError::GitHub(format!("HTTP {status}: {snippet}")));
    }
    #[derive(Deserialize)]
    struct B {
        #[serde(default)]
        protected: bool,
    }
    serde_json::from_str::<B>(&body)
        .map(|b| b.protected)
        .map_err(|e| VcsError::GitHub(format!("unexpected response: {e}")))
}

/// A pull request to open.
#[derive(Debug, Clone)]
pub struct NewPullRequest<'a> {
    /// Repository owner.
    pub owner: &'a str,
    /// Repository name.
    pub repo: &'a str,
    /// Branch holding the changes.
    pub head: &'a str,
    /// Branch to merge into.
    pub base: &'a str,
    /// Title (first line of the commit message).
    pub title: &'a str,
    /// Request-level diff, rendered into the body.
    pub summary: &'a ChangeSummary,
}

/// Open a pull request with the request-level diff as its body.
pub async fn open_pull_request(
    token: &Token,
    api_url: &str,
    pr: &NewPullRequest<'_>,
) -> Result<PullRequest> {
    segment("owner", pr.owner)?;
    segment("repository", pr.repo)?;
    let url = format!(
        "{}/repos/{}/{}/pulls",
        api_url.trim_end_matches('/'),
        pr.owner,
        pr.repo
    );
    let body = serde_json::json!({
        "title": pr.title.lines().next().unwrap_or("Update collection"),
        "head": pr.head,
        "base": pr.base,
        "body": pr_body(pr.summary),
    });
    let resp = client()?
        .post(url)
        .header("Accept", "application/vnd.github+json")
        .bearer_auth(token.expose())
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(api_err)?;
    let status = resp.status();
    let text = resp.text().await.map_err(api_err)?;
    if !status.is_success() {
        let snippet: String = text.chars().take(300).collect();
        return Err(VcsError::GitHub(format!("HTTP {status}: {snippet}")));
    }
    serde_json::from_str(&text).map_err(|e| VcsError::GitHub(format!("unexpected response: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::RequestRef;

    fn rr(method: &str, name: &str) -> RequestRef {
        RequestRef {
            path: format!("{name}.req.toml"),
            name: name.into(),
            method: method.into(),
        }
    }

    fn summary() -> ChangeSummary {
        ChangeSummary {
            collections: vec![CollectionChanges {
                collection: "api".into(),
                added: vec![rr("POST", "Create user")],
                modified: vec![Modified {
                    request: rr("GET", "List users"),
                    fields: vec!["url"],
                }],
                ..Default::default()
            }],
            warnings: vec![],
        }
    }

    #[test]
    fn message_matches_the_approved_example() {
        assert_eq!(
            commit_message(&summary()),
            "Add POST Create user; update GET List users URL"
        );
    }

    #[test]
    fn long_messages_move_to_the_body() {
        let mut s = summary();
        s.collections[0].removed = vec![rr("DELETE", "Remove everything forever")];
        let m = commit_message(&s);
        let (subject, body) = m.split_once("\n\n").unwrap();
        assert_eq!(subject, "Update 3 request changes");
        assert!(body.contains("- Add POST Create user") && body.contains("- Remove DELETE"));
    }

    #[test]
    fn empty_summary_has_fallback_message() {
        assert_eq!(
            commit_message(&ChangeSummary::default()),
            "Update collection"
        );
    }

    #[test]
    fn multiple_fields_are_joined() {
        let m = Modified {
            request: rr("GET", "A"),
            fields: vec!["url", "headers", "body"],
        };
        assert_eq!(modified_phrase(&m), "update GET A URL, headers and body");
    }

    #[test]
    fn branch_names() {
        let none = |_: &str| false;
        assert_eq!(
            branch_name("Manish K.", "Add POST Create user; update", none),
            "rigel/manish-k/add-post-create-user-update"
        );
        assert_eq!(branch_name("", "", none), "rigel/user/update");
        let taken = |n: &str| n == "rigel/a/x" || n == "rigel/a/x-2";
        assert_eq!(branch_name("a", "x", taken), "rigel/a/x-3");
        let evil = branch_name("--evil", "--upload-pack=x", none);
        assert!(evil.starts_with("rigel/"), "{evil}");
    }

    #[test]
    fn policy_decisions() {
        use PublishPolicy::*;
        assert_eq!(decide(Direct, false), Decision::Direct);
        assert_eq!(decide(Pr, false), Decision::Pr { fallback: false });
        assert_eq!(decide(Ask, false), Decision::Ask);
        assert_eq!(decide(Direct, true), Decision::Pr { fallback: true });
        assert_eq!(decide(Ask, true), Decision::Pr { fallback: true });
        assert_eq!(decide(Pr, true), Decision::Pr { fallback: false });
    }

    #[test]
    fn path_exclusions() {
        for p in [
            "api/.rigel/drafts/a.toml",
            "api/drafts/x.req.toml",
            "api/.env",
            "api/.env.production",
            "api/environments/prod.local.toml",
            "api/secrets.toml",
            "api/client.pem",
            "api/id.key",
        ] {
            assert!(excluded_reason(p).is_some(), "{p}");
        }
        for p in [
            "api/rigel.toml",
            "api/users/get.req.toml",
            "api/environments/dev.toml",
        ] {
            assert!(excluded_reason(p).is_none(), "{p}");
        }
    }

    #[test]
    fn remotes_parse() {
        let exp = Some(("github.com".into(), "o".into(), "r".into()));
        assert_eq!(parse_remote("https://github.com/o/r.git"), exp);
        assert_eq!(parse_remote("https://tok@github.com/o/r"), exp);
        assert_eq!(parse_remote("git@github.com:o/r.git"), exp);
        assert_eq!(parse_remote("ssh://git@github.com/o/r.git"), exp);
        assert_eq!(parse_remote("/tmp/origin.git"), None);
        assert_eq!(parse_remote("https://github.com/o/r/extra"), None);
    }

    #[test]
    fn pr_body_lists_changes() {
        let b = pr_body(&summary());
        assert!(b.contains("### api"));
        assert!(b.contains("Added `POST` Create user"));
        assert!(b.contains("Modified `GET` List users (url)"));
    }
}
