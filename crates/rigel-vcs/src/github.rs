//! GitHub API: list the repositories a token can see.

use std::process::{Command, Stdio};

use serde::Deserialize;
use url::Url;

use crate::{Result, VcsError};

/// Default GitHub API base URL.
pub const DEFAULT_API_URL: &str = "https://api.github.com";

/// An access token. Its `Debug` output is redacted.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// Wrap a token string.
    pub fn new(s: impl Into<String>) -> Token {
        Token(s.into())
    }
}

impl Token {
    /// The raw token, for building authorization headers inside this crate.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(***)")
    }
}

/// Find a token: `GITHUB_TOKEN`, then `GH_TOKEN`, then `gh auth token`.
pub fn resolve_token() -> Option<Token> {
    for var in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
        {
            return Some(Token(v.trim().to_owned()));
        }
    }
    let out = Command::new("gh")
        .args(["auth", "token"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let t = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !t.is_empty()).then_some(Token(t))
}

/// A GitHub repository.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RepoInfo {
    /// `owner/name`.
    pub full_name: String,
    /// HTTPS clone URL.
    pub clone_url: String,
    /// SSH clone URL.
    #[serde(default)]
    pub ssh_url: String,
    /// Web URL.
    #[serde(default)]
    pub html_url: String,
    /// Private repository.
    #[serde(default)]
    pub private: bool,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Default branch.
    #[serde(default)]
    pub default_branch: String,
}

/// Which repositories to list.
#[derive(Debug, Clone, Default)]
pub struct RepoFilter {
    /// Only this organization's repositories.
    pub org: Option<String>,
    /// Case-insensitive substring of the full name.
    pub query: Option<String>,
}

fn next_link(header: &str) -> Option<String> {
    header.split(',').find_map(|part| {
        let (url, rels) = part.split_once(';')?;
        rels.contains("rel=\"next\"").then(|| {
            url.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
    })
}

/// List repositories (the user's, their orgs', or one org's), following `Link` pagination.
pub async fn list_repos(
    token: &Token,
    base_url: &str,
    filter: &RepoFilter,
) -> Result<Vec<RepoInfo>> {
    let base = Url::parse(base_url.trim_end_matches('/'))
        .map_err(|e| VcsError::GitHub(format!("bad base URL: {e}")))?;
    let path = match &filter.org {
        Some(org) => {
            if org.is_empty()
                || !org
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return Err(VcsError::Invalid {
                    what: "organization",
                    reason: format!("{org:?}"),
                });
            }
            format!(
                "{}/orgs/{org}/repos?per_page=100",
                base.path().trim_end_matches('/')
            )
        }
        None => format!(
            "{}/user/repos?per_page=100&affiliation=owner,collaborator,organization_member",
            base.path().trim_end_matches('/')
        ),
    };
    let mut next = Some(
        base.join(&path)
            .map_err(|e| VcsError::GitHub(e.to_string()))?,
    );
    let client = reqwest::Client::builder()
        .user_agent("rigel")
        .build()
        .map_err(|e| VcsError::GitHub(e.to_string()))?;
    let mut repos = Vec::new();
    let mut pages = 0;
    while let Some(url) = next.take() {
        pages += 1;
        if pages > 200 {
            break;
        }
        let resp = client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .bearer_auth(&token.0)
            .send()
            .await
            .map_err(|e| VcsError::GitHub(e.without_url().to_string()))?;
        let status = resp.status();
        let link = resp
            .headers()
            .get("link")
            .and_then(|v| v.to_str().ok())
            .and_then(next_link);
        let body = resp
            .text()
            .await
            .map_err(|e| VcsError::GitHub(e.without_url().to_string()))?;
        if !status.is_success() {
            let snippet: String = body.chars().take(200).collect();
            return Err(VcsError::GitHub(format!("HTTP {status}: {snippet}")));
        }
        let page: Vec<RepoInfo> = serde_json::from_str(&body)
            .map_err(|e| VcsError::GitHub(format!("unexpected response: {e}")))?;
        repos.extend(page);
        // Only follow pagination on the same origin so the token cannot leak.
        next = link
            .and_then(|l| Url::parse(&l).ok())
            .filter(|u| u.origin() == base.origin());
    }
    if let Some(q) = &filter.query {
        let q = q.to_lowercase();
        repos.retain(|r| r.full_name.to_lowercase().contains(&q));
    }
    Ok(repos)
}
