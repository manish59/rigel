//! Pull request review data: changed requests and environments with their
//! semantic diffs, comments per file, and check status.
//!
//! The provider supplies the pull request, comments and checks; the changed
//! files and request-level diff come from the local repository after
//! fetching the PR's refs, so they use the same diff as `rigel git diff`.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::Result;
use crate::diff::{ChangeSummary, diff_trees};
use crate::git::{Repo, validate_ref};
use crate::provider::{
    CheckState, PrCheck, PrComment, Provider, PullRequestInfo, RepoRef, overall_state,
};

/// A file changed by the pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    /// Path relative to the repo root.
    pub path: String,
    /// `added`, `modified`, `deleted` or `renamed`.
    pub status: &'static str,
    /// `request`, `environment`, `folder`, `collection` or `other`.
    pub kind: &'static str,
}

/// Everything a review screen shows for one pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrReview {
    /// The pull request.
    pub pr: PullRequestInfo,
    /// Changed files.
    pub files: Vec<ChangedFile>,
    /// Request-level (semantic) diff.
    pub changes: ChangeSummary,
    /// Comments attached to a file, keyed by path, in the order given.
    pub comments_by_file: BTreeMap<String, Vec<PrComment>>,
    /// Comments not attached to a file.
    pub general_comments: Vec<PrComment>,
    /// Individual checks.
    pub checks: Vec<PrCheck>,
    /// Overall check state.
    pub checks_state: CheckState,
    /// Problems such as a diff that could not be computed.
    pub warnings: Vec<String>,
}

pub(crate) fn kind_of(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.ends_with(".req.toml") {
        "request"
    } else if name == "folder.toml" {
        "folder"
    } else if name == "rigel.toml" {
        "collection"
    } else if name.ends_with(".toml") && path.split('/').rev().nth(1) == Some("environments") {
        "environment"
    } else {
        "other"
    }
}

/// Fetch the PR's head and base into `refs/rigel/pr/<n>/*` and diff them.
///
/// Blocking: run it with `spawn_blocking` from async code.
pub fn local_changes(
    repo: &Repo,
    pr: &PullRequestInfo,
    head_ref: Option<&str>,
) -> Result<(Vec<ChangedFile>, ChangeSummary)> {
    validate_ref("branch", &pr.source_branch)?;
    validate_ref("branch", &pr.target_branch)?;
    let n = pr.number;
    let (head, base) = (
        format!("refs/rigel/pr/{n}/head"),
        format!("refs/rigel/pr/{n}/base"),
    );
    let remote = repo
        .try_text(&["config", "--get", "remote.origin.url"])
        .map_or("origin", |_| "origin");
    let head_src =
        head_ref.map_or_else(|| format!("refs/heads/{}", pr.source_branch), str::to_owned);
    let h = format!("+{head_src}:{head}");
    let b = format!("+refs/heads/{}:{base}", pr.target_branch);
    repo.run(&["fetch", "--no-tags", "--", remote, &h, &b])?;
    let mb = repo.text(&["merge-base", &base, &head])?;
    let out = repo.run_ro(&["diff", "--name-status", "-z", "-M", &mb, &head])?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut parts = text.split('\0').filter(|s| !s.is_empty());
    let mut files = Vec::new();
    while let Some(code) = parts.next() {
        let Some(first) = parts.next() else { break };
        let (status, path) = match code.chars().next() {
            Some('A') => ("added", first),
            Some('D') => ("deleted", first),
            Some('R' | 'C') => ("renamed", parts.next().unwrap_or(first)),
            _ => ("modified", first),
        };
        files.push(ChangedFile {
            path: path.to_owned(),
            status,
            kind: kind_of(path),
        });
    }
    Ok((files, diff_trees(repo, &mb, &head)))
}

/// Combine provider data with the local diff into one review.
pub fn assemble(
    pr: PullRequestInfo,
    comments: Vec<PrComment>,
    checks: Vec<PrCheck>,
    local: Option<(Vec<ChangedFile>, ChangeSummary)>,
    mut warnings: Vec<String>,
) -> PrReview {
    let mut comments_by_file: BTreeMap<String, Vec<PrComment>> = BTreeMap::new();
    let mut general_comments = Vec::new();
    for c in comments {
        match c.file.clone() {
            Some(f) => comments_by_file.entry(f).or_default().push(c),
            None => general_comments.push(c),
        }
    }
    let (files, changes) = local.unwrap_or_else(|| {
        warnings.push("no local checkout: changed files and request diffs are unavailable".into());
        (Vec::new(), ChangeSummary::default())
    });
    PrReview {
        checks_state: overall_state(&checks),
        pr,
        files,
        changes,
        comments_by_file,
        general_comments,
        checks,
        warnings,
    }
}

/// Fetch the PR, comments and checks from the provider, and the diff from `local` when given.
///
/// The local git work blocks briefly; call from `spawn_blocking` on a UI thread.
pub async fn review<P: Provider>(
    provider: &P,
    repo: &RepoRef,
    local: Option<&Repo>,
    number: u64,
) -> Result<PrReview> {
    let pr = provider.get_pr(repo, number).await?;
    let comments = provider.pr_comments(repo, number).await?;
    let mut warnings = Vec::new();
    let checks = match provider.pr_checks(repo, number).await {
        Ok(c) => c,
        Err(e) => {
            warnings.push(format!("checks unavailable: {e}"));
            Vec::new()
        }
    };
    let local = match local {
        Some(r) => match local_changes(r, &pr, provider.pr_head_ref(number).as_deref()) {
            Ok(l) => Some(l),
            Err(e) => {
                warnings.push(format!("local diff failed: {e}"));
                None
            }
        },
        None => None,
    };
    Ok(assemble(pr, comments, checks, local, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::PrState;

    fn pr() -> PullRequestInfo {
        PullRequestInfo {
            number: 1,
            title: "t".into(),
            state: PrState::Open,
            author: "a".into(),
            source_branch: "f".into(),
            target_branch: "main".into(),
            web_url: String::new(),
            body: String::new(),
            draft: false,
            head_sha: None,
        }
    }

    fn comment(file: Option<&str>) -> PrComment {
        PrComment {
            id: "1".into(),
            author: "a".into(),
            body: "b".into(),
            file: file.map(str::to_owned),
            line: None,
            created_at: String::new(),
        }
    }

    #[test]
    fn groups_comments_by_file() {
        let r = assemble(
            pr(),
            vec![
                comment(Some("a.req.toml")),
                comment(None),
                comment(Some("a.req.toml")),
            ],
            vec![],
            None,
            vec![],
        );
        assert_eq!(r.comments_by_file["a.req.toml"].len(), 2);
        assert_eq!(r.general_comments.len(), 1);
        assert_eq!(r.warnings.len(), 1);
    }

    #[test]
    fn classifies_files() {
        assert_eq!(kind_of("api/x/get.req.toml"), "request");
        assert_eq!(kind_of("api/environments/dev.toml"), "environment");
        assert_eq!(kind_of("api/folder.toml"), "folder");
        assert_eq!(kind_of("README.md"), "other");
    }
}
